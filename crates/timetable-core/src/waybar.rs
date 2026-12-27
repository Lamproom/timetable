//! Reads waybar's config (`config.jsonc`): where the bar is, and whether a
//! module runs `timetable bar` (`timetable doctor`). The drawer no longer
//! borrows the bar's look; it wears bar-anchor's, like every drawer.
//!
//! A small, forgiving parser: anything it cannot read is left out.

use std::path::PathBuf;

/// Where the bar is, from its config.
#[derive(Debug, Clone, PartialEq, Default)]
pub struct BarLayout {
    pub position: Option<String>,
    pub height: Option<u32>,
    pub layer: Option<String>,
}

impl BarLayout {
    /// What `bar_anchor` needs to open the drawer from this bar under a
    /// compositor that cannot say where the cursor is (sway, niri).
    pub fn hint(&self) -> bar_anchor::BarHint {
        let edge = match self.position.as_deref() {
            Some("bottom") => bar_anchor::Edge::Bottom,
            Some("left") => bar_anchor::Edge::Left,
            Some("right") => bar_anchor::Edge::Right,
            _ => bar_anchor::Edge::Top,
        };
        bar_anchor::BarHint {
            edge: Some(edge),
            size: self.height.map(f64::from),
            along: None,
        }
    }
}

/// `config.jsonc`, then `config`, as waybar looks for them.
pub fn config_path() -> Option<PathBuf> {
    let dir = crate::paths::waybar_dir();
    ["config.jsonc", "config"]
        .iter()
        .map(|n| dir.join(n))
        .find(|p| p.exists())
}

pub fn load_layout() -> Option<BarLayout> {
    std::fs::read_to_string(config_path()?)
        .ok()
        .map(|t| parse_config(&t))
}

/// Removes `//` and `/* */` comments and trailing commas, leaving strings
/// alone, so serde_json can read waybar's JSONC.
pub fn strip_jsonc(s: &str) -> String {
    let c: Vec<char> = s.chars().collect();
    let mut out = String::with_capacity(s.len());
    let mut i = 0;
    let mut in_str = false;
    while i < c.len() {
        let ch = c[i];
        let next = c.get(i + 1).copied();
        if in_str {
            out.push(ch);
            if ch == '\\' {
                if let Some(n) = next {
                    out.push(n);
                    i += 1;
                }
            } else if ch == '"' {
                in_str = false;
            }
            i += 1;
        } else if ch == '"' {
            in_str = true;
            out.push(ch);
            i += 1;
        } else if ch == '/' && next == Some('/') {
            while i < c.len() && c[i] != '\n' {
                i += 1;
            }
        } else if ch == '/' && next == Some('*') {
            i += 2;
            while i < c.len() && !(c[i] == '*' && c.get(i + 1) == Some(&'/')) {
                i += 1;
            }
            i += 2;
        } else if ch == ','
            && c[i + 1..]
                .iter()
                .find(|x| !x.is_whitespace())
                .is_some_and(|x| *x == '}' || *x == ']')
        {
            i += 1;
        } else {
            out.push(ch);
            i += 1;
        }
    }
    out
}

pub fn parse_config(text: &str) -> BarLayout {
    let Ok(v) = serde_json::from_str::<serde_json::Value>(&strip_jsonc(text)) else {
        return BarLayout::default();
    };
    // A config may hold one bar or a list of bars; the first one wins.
    let bar = match &v {
        serde_json::Value::Array(a) => a.first().cloned().unwrap_or_default(),
        other => other.clone(),
    };
    BarLayout {
        position: bar
            .get("position")
            .and_then(|p| p.as_str())
            .map(String::from),
        height: bar.get("height").and_then(|h| h.as_u64()).map(|h| h as u32),
        layer: bar.get("layer").and_then(|l| l.as_str()).map(String::from),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn jsonc_config() {
        let cfg = r#"{
  // the bar
  "layer": "top",
  "position": "bottom", /* where */
  "height": 24,
  "format": "{icon} // not a comment °C 󰓅",
  "modules-right": ["cpu", "memory",],
}"#;
        let l = parse_config(cfg);
        assert_eq!(l.position.as_deref(), Some("bottom"));
        assert_eq!(l.height, Some(24));
        assert_eq!(l.layer.as_deref(), Some("top"));
        assert!(strip_jsonc(cfg).contains("// not a comment °C 󰓅"));
    }

    #[test]
    fn list_of_bars() {
        let l = parse_config(r#"[{"position":"left"},{"position":"top"}]"#);
        assert_eq!(l.position.as_deref(), Some("left"));
    }
}
