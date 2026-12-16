use sipa_plugin_sdk::PluginThemeOverride;
use slint::Color;

/// Supported global application themes.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum GlobalTheme {
    #[default]
    Dark,
    Light,
    /// Pale green with walnut accents.
    Woods,
    /// Playful pink/berry palette.
    Bubblegum,
    /// Black with electric green highlights.
    Midnight,
}

impl GlobalTheme {
    pub fn parse(name: &str) -> Self {
        match name.trim().to_ascii_lowercase().as_str() {
            "light" => Self::Light,
            "woods" => Self::Woods,
            "bubblegum" => Self::Bubblegum,
            "midnight" => Self::Midnight,
            _ => Self::Dark,
        }
    }

    pub fn palette(self) -> ThemePalette {
        match self {
            Self::Dark => ThemePalette {
                bg: hex("#111318"),
                surface: hex("#161920"),
                surface_alt: hex("#12151b"),
                card: hex("#1e232e"),
                border: hex("#262c38"),
                text: hex("#e6edf3"),
                text_muted: hex("#8b949e"),
                accent: hex("#3b82f6"),
                accent_bg: hex("#1e2b45"),
            },
            Self::Light => ThemePalette {
                bg: hex("#f7f8fa"),
                surface: hex("#ffffff"),
                surface_alt: hex("#f1f3f7"),
                card: hex("#e8ecf2"),
                border: hex("#dde2ea"),
                text: hex("#181c22"),
                text_muted: hex("#5f6b7a"),
                accent: hex("#2563eb"),
                accent_bg: hex("#e0ecff"),
            },
            Self::Woods => ThemePalette {
                bg: hex("#e1f3df"),
                surface: hex("#edfbe9"),
                surface_alt: hex("#d9f1d5"),
                card: hex("#c8e7c2"),
                border: hex("#accba6"),
                text: hex("#30271e"),
                text_muted: hex("#62503f"),
                accent: hex("#844822"),
                accent_bg: hex("#f4dfca"),
            },
            Self::Bubblegum => ThemePalette {
                bg: hex("#fff2f7"),
                surface: hex("#ffe6f0"),
                surface_alt: hex("#ffdbe9"),
                card: hex("#ffcee2"),
                border: hex("#f2b1cf"),
                text: hex("#471734"),
                text_muted: hex("#87466c"),
                accent: hex("#e11d74"),
                accent_bg: hex("#fcc0dc"),
            },
            Self::Midnight => ThemePalette {
                bg: hex("#000000"),
                surface: hex("#000000"),
                surface_alt: hex("#090c0a"),
                card: hex("#142019"),
                border: hex("#293e30"),
                text: hex("#edfff2"),
                text_muted: hex("#a1b9a8"),
                accent: hex("#39ff74"),
                accent_bg: hex("#073a1b"),
            },
        }
    }
}

/// Resolved concrete Slint color palette for the host shell or an individual plugin view.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct ThemePalette {
    pub bg: Color,
    pub surface: Color,
    pub surface_alt: Color,
    pub card: Color,
    pub border: Color,
    pub text: Color,
    pub text_muted: Color,
    pub accent: Color,
    pub accent_bg: Color,
}

impl ThemePalette {
    /// Applies an optional per-plugin theme override without mutating the global palette.
    pub fn with_plugin_override(mut self, override_opt: Option<&PluginThemeOverride>) -> Self {
        let Some(ov) = override_opt else {
            return self;
        };
        if let Some(c) = ov.surface.as_deref().and_then(parse_hex_color) {
            self.surface = c;
        }
        if let Some(c) = ov.surface_alt.as_deref().and_then(parse_hex_color) {
            self.surface_alt = c;
        }
        if let Some(c) = ov.border.as_deref().and_then(parse_hex_color) {
            self.border = c;
        }
        if let Some(c) = ov.text.as_deref().and_then(parse_hex_color) {
            self.text = c;
        }
        if let Some(c) = ov.text_muted.as_deref().and_then(parse_hex_color) {
            self.text_muted = c;
        }
        if let Some(c) = ov.accent.as_deref().and_then(parse_hex_color) {
            self.accent = c;
        }
        self
    }
}

/// Parses a `#RRGGBB` or `#RRGGBBAA` hex color string into a [`slint::Color`].
pub fn parse_hex_color(input: &str) -> Option<Color> {
    let s = input.trim().trim_start_matches('#');
    match s.len() {
        6 => {
            let r = u8::from_str_radix(&s[0..2], 16).ok()?;
            let g = u8::from_str_radix(&s[2..4], 16).ok()?;
            let b = u8::from_str_radix(&s[4..6], 16).ok()?;
            Some(Color::from_rgb_u8(r, g, b))
        }
        8 => {
            let r = u8::from_str_radix(&s[0..2], 16).ok()?;
            let g = u8::from_str_radix(&s[2..4], 16).ok()?;
            let b = u8::from_str_radix(&s[4..6], 16).ok()?;
            let a = u8::from_str_radix(&s[6..8], 16).ok()?;
            Some(Color::from_argb_u8(a, r, g, b))
        }
        _ => None,
    }
}

fn hex(s: &str) -> Color {
    parse_hex_color(s).expect("built-in theme hex color must be valid")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_global_themes_and_plugin_override_isolation() {
        let woods = GlobalTheme::parse("Woods").palette();
        let bubblegum = GlobalTheme::parse("Bubblegum").palette();
        assert_ne!(woods.bg, bubblegum.bg);

        let override_cfg = PluginThemeOverride {
            surface: Some("#202020".into()),
            accent: Some("#ff0000".into()),
            ..Default::default()
        };
        let overridden = woods.with_plugin_override(Some(&override_cfg));
        assert_eq!(overridden.surface, hex("#202020"));
        assert_eq!(overridden.accent, hex("#ff0000"));
        assert_eq!(overridden.text, woods.text);
        assert_ne!(woods.surface, overridden.surface);
    }
}
