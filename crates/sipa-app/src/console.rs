use std::io::{Read, Write};
use std::path::PathBuf;
use std::sync::mpsc::{self, SyncSender};
use std::thread;
use std::time::Duration;

use portable_pty::{CommandBuilder, PtySize, native_pty_system};

/// A shell executable discovered on the host operating system.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ShellInfo {
    pub label: String,
    pub program: PathBuf,
    pub args: Vec<String>,
}

/// Detects available interactive shells on the current OS by scanning `PATH`
/// (and standard system locations).
pub fn detect_available_shells() -> Vec<ShellInfo> {
    let mut found = Vec::new();

    #[cfg(target_os = "windows")]
    let candidates: &[(&str, &str, &[&str])] = &[
        ("PowerShell 7 (pwsh)", "pwsh.exe", &["-NoLogo"]),
        ("Windows PowerShell", "powershell.exe", &["-NoLogo"]),
        ("CMD", "cmd.exe", &[]),
        ("Bash", "bash.exe", &[]),
        ("WSL", "wsl.exe", &[]),
    ];

    #[cfg(not(target_os = "windows"))]
    let candidates: &[(&str, &str, &[&str])] = &[
        ("Zsh", "zsh", &[]),
        ("Bash", "bash", &[]),
        ("Fish", "fish", &[]),
        ("POSIX sh", "sh", &[]),
    ];

    for (label, binary, args) in candidates {
        if let Some(path) = find_on_path(binary) {
            found.push(ShellInfo {
                label: (*label).to_string(),
                program: path,
                args: args.iter().map(|a| (*a).to_string()).collect(),
            });
        }
    }

    found
}

fn find_on_path(binary: &str) -> Option<PathBuf> {
    let path_var = std::env::var_os("PATH")?;
    for dir in std::env::split_paths(&path_var) {
        let candidate = dir.join(binary);
        if candidate.is_file() {
            return Some(candidate);
        }
    }
    None
}

enum Event {
    Output(Vec<u8>),
    Input(String),
    Resize(PtySize),
    Clear,
    Stop,
}

/// Snapshot of the terminal screen text and cursor coordinates.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ConsoleSnapshot {
    pub text: String,
    pub cursor_row: i32,
    pub cursor_col: i32,
    pub cursor_visible: bool,
}

impl ConsoleSnapshot {
    pub fn message(text: impl Into<String>) -> Self {
        Self {
            text: text.into(),
            cursor_row: 0,
            cursor_col: 0,
            cursor_visible: false,
        }
    }
}

#[derive(Default)]
pub struct EmbeddedConsole {
    events: Option<SyncSender<Event>>,
    pub generation: u64,
}

impl EmbeddedConsole {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn start(&mut self, shell: ShellInfo, render: impl Fn(ConsoleSnapshot) + Send + 'static) {
        self.stop();
        let (tx, rx) = mpsc::sync_channel(128);
        self.events = Some(tx.clone());
        thread::spawn(move || {
            if let Err(error) = run_terminal(shell, tx, rx, &render) {
                render(ConsoleSnapshot::message(format!("[console] {error}")));
            }
        });
    }

    pub fn input(&self, text: String) -> Result<(), String> {
        self.events
            .as_ref()
            .ok_or("No shell available")?
            .try_send(Event::Input(text))
            .map_err(|e| format!("Terminal input: {e}"))
    }

    pub fn resize(&self, cols: i32, rows: i32) {
        if let Some(tx) = &self.events {
            let _ = tx.try_send(Event::Resize(PtySize {
                cols: cols.clamp(20, 500) as u16,
                rows: rows.clamp(3, 150) as u16,
                ..Default::default()
            }));
        }
    }

    pub fn clear(&self) {
        if let Some(tx) = &self.events {
            let _ = tx.try_send(Event::Clear);
        }
    }

    fn stop(&mut self) {
        if let Some(tx) = self.events.take() {
            let _ = tx.send(Event::Stop);
        }
    }
}

impl Drop for EmbeddedConsole {
    fn drop(&mut self) {
        self.stop();
    }
}

// Interactive shells may ask for the cursor position before drawing their prompt.
struct Replies(mpsc::Sender<String>);

impl vt100::Callbacks for Replies {
    fn unhandled_csi(
        &mut self,
        screen: &mut vt100::Screen,
        _: Option<u8>,
        _: Option<u8>,
        params: &[&[u16]],
        command: char,
    ) {
        if command == 'n' && params == [&[6][..]] {
            let (row, col) = screen.cursor_position();
            let _ = self.0.send(format!("\x1b[{};{}R", row + 1, col + 1));
        }
    }
}

fn run_terminal(
    shell: ShellInfo,
    tx: SyncSender<Event>,
    rx: mpsc::Receiver<Event>,
    render: &impl Fn(ConsoleSnapshot),
) -> Result<(), Box<dyn std::error::Error + Send + Sync>> {
    let mut size = PtySize {
        rows: 16,
        cols: 100,
        ..Default::default()
    };
    let pair = native_pty_system().openpty(size)?;
    let mut cmd = CommandBuilder::new(shell.program);
    cmd.args(shell.args);
    cmd.cwd(std::env::current_dir()?);
    cmd.env("TERM", "xterm");
    let mut reader = pair.master.try_clone_reader()?;
    let mut writer = pair.master.take_writer()?;
    let mut child = pair.slave.spawn_command(cmd)?;
    drop(pair.slave);

    // Drain both sides independently so a busy program cannot block UI input.
    thread::spawn(move || {
        let mut bytes = [0; 8192];
        while let Ok(n) = reader.read(&mut bytes) {
            if n == 0 || tx.send(Event::Output(bytes[..n].to_vec())).is_err() {
                break;
            }
        }
    });
    let (input, writes) = mpsc::channel::<String>();
    thread::spawn(move || {
        for data in writes {
            if writer
                .write_all(data.as_bytes())
                .and_then(|_| writer.flush())
                .is_err()
            {
                break;
            }
        }
    });

    let mut parser =
        vt100::Parser::new_with_callbacks(size.rows, size.cols, 500, Replies(input.clone()));
    let mut dirty = false;
    let mut last = std::time::Instant::now();
    loop {
        match rx.recv_timeout(Duration::from_millis(16)) {
            Ok(Event::Stop) | Err(mpsc::RecvTimeoutError::Disconnected) => {
                let _ = child.kill();
                let _ = child.wait();
                break;
            }
            Ok(Event::Input(data)) => {
                let _ = input.send(data);
            }
            Ok(Event::Resize(next)) => {
                if next != size && pair.master.resize(next).is_ok() {
                    size = next;
                    parser.screen_mut().set_size(size.rows, size.cols);
                    dirty = true;
                }
            }
            Ok(Event::Clear) => {
                // Retain the shell's physical cursor coordinates for its next redraw.
                let (row, col) = parser.screen().cursor_position();
                let prompt = parser
                    .screen()
                    .rows(0, size.cols)
                    .nth(row as usize)
                    .unwrap_or_default();
                parser = vt100::Parser::new_with_callbacks(
                    size.rows,
                    size.cols,
                    500,
                    Replies(input.clone()),
                );
                parser.process(
                    format!("\x1b[{};1H{prompt}\x1b[{};{}H", row + 1, row + 1, col + 1).as_bytes(),
                );
                dirty = true;
            }
            Ok(Event::Output(bytes)) => {
                parser.process(&bytes);
                dirty = true;
            }
            Err(mpsc::RecvTimeoutError::Timeout) => {
                if let Some(status) = child.try_wait()? {
                    render(ConsoleSnapshot::message(format!(
                        "{}\n[{} exited: {status}]",
                        parser.screen().contents(),
                        shell.label
                    )));
                    break;
                }
            }
        }
        if dirty && last.elapsed() >= Duration::from_millis(16) {
            render(transcript(parser.screen_mut()));
            dirty = false;
            last = std::time::Instant::now();
        }
    }
    Ok(())
}

fn transcript(screen: &mut vt100::Screen) -> ConsoleSnapshot {
    let (rows, cols) = screen.size();
    let mut lines = Vec::new();
    screen.set_scrollback(usize::MAX);
    let mut offset = screen.scrollback();
    while offset > 0 {
        lines.extend(screen.rows(0, cols).take(offset));
        offset = offset.saturating_sub(rows as usize);
        screen.set_scrollback(offset);
    }
    let (row, col) = screen.cursor_position();
    let cursor = lines.len() + usize::from(row);
    lines.extend(screen.rows(0, cols));

    let first = lines
        .iter()
        .position(|line| !line.is_empty())
        .unwrap_or(cursor)
        .min(cursor);
    let last = lines
        .iter()
        .rposition(|line| !line.is_empty())
        .unwrap_or(cursor)
        .max(cursor)
        .min(lines.len().saturating_sub(1));

    let text = if lines.is_empty() {
        String::new()
    } else {
        lines[first..=last].join("\n")
    };

    ConsoleSnapshot {
        text,
        cursor_row: (cursor.saturating_sub(first)) as i32,
        cursor_col: col.min(cols) as i32,
        cursor_visible: !screen.hide_cursor(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn terminal_renders_partial_prompts_and_scrollback() {
        let mut parser = vt100::Parser::new(3, 40, 10);
        parser.process(b"one\r\ntwo\r\nthree\r\nfour\r\nfive\r\nsix\r\n");
        parser.process(b"\x1b[32mPS>\x1b[0m ");
        let snap = transcript(parser.screen_mut());
        assert_eq!(snap.text, "one\ntwo\nthree\nfour\nfive\nsix\nPS> ");
        assert_eq!(snap.cursor_row, 6);
        assert_eq!(snap.cursor_col, 4);
        assert!(snap.cursor_visible);

        parser.process("café".as_bytes());
        let snap = transcript(parser.screen_mut());
        assert!(snap.text.ends_with("PS> café"));
        assert_eq!(snap.cursor_row, 6);
        assert_eq!(snap.cursor_col, 8);
    }

    #[test]
    fn test_detect_available_shells_finds_at_least_one() {
        let shells = detect_available_shells();
        assert!(
            !shells.is_empty(),
            "expected at least one shell on PATH (e.g. CMD/PowerShell or sh/bash)"
        );
    }
}
