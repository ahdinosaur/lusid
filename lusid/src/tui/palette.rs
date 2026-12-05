//! Status badge palette for the Tree and Epochs pages. Glyph and colour
//! live in one place so per-page rendering shares one source of truth.

use ratatui::style::{Color, Modifier, Style};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Badge {
    /// The selection of the run does not cover it.
    LeftOut,
    /// Not started, or probed with no answer before the run ended.
    Planned,
    /// Probing or applying.
    Running,
    /// Resolved with no change.
    Ok,
    /// A preview could not probe it until what it requires is applied.
    Unknown,
    /// Resolved with a pending or applied change.
    Changed,
    /// Failed: the atom's probe, or an operation during apply.
    Failed,
}

impl Badge {
    pub const fn glyph(self) -> &'static str {
        match self {
            Badge::LeftOut => "·",
            Badge::Planned => "▸",
            Badge::Running => "↻",
            Badge::Ok => "✓",
            Badge::Unknown => "?",
            Badge::Changed => "~",
            Badge::Failed => "✗",
        }
    }

    pub fn style(self) -> Style {
        match self {
            Badge::LeftOut => Style::default()
                .fg(Color::DarkGray)
                .add_modifier(Modifier::DIM),
            Badge::Planned => Style::default().fg(Color::DarkGray),
            Badge::Running => Style::default().fg(Color::Blue),
            Badge::Ok => Style::default()
                .fg(Color::Green)
                .add_modifier(Modifier::DIM),
            Badge::Unknown => Style::default().fg(Color::Magenta),
            Badge::Changed => Style::default().fg(Color::Yellow),
            Badge::Failed => Style::default().fg(Color::Red).add_modifier(Modifier::BOLD),
        }
    }
}

/// Merge two child badges into a single parent rollup. Precedence:
/// `Failed > Running > Changed > Unknown > Ok > Planned > LeftOut`. Applied
/// repeatedly across a branch's children to derive the branch badge.
pub fn rollup(a: Badge, b: Badge) -> Badge {
    use Badge::*;
    let rank = |x: Badge| match x {
        Failed => 6,
        Running => 5,
        Changed => 4,
        Unknown => 3,
        Ok => 2,
        Planned => 1,
        LeftOut => 0,
    };
    if rank(b) > rank(a) { b } else { a }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rollup_precedence() {
        assert_eq!(rollup(Badge::LeftOut, Badge::Planned), Badge::Planned);
        assert_eq!(rollup(Badge::Planned, Badge::Ok), Badge::Ok);
        assert_eq!(rollup(Badge::Ok, Badge::Unknown), Badge::Unknown);
        assert_eq!(rollup(Badge::Unknown, Badge::Changed), Badge::Changed);
        assert_eq!(rollup(Badge::Ok, Badge::Changed), Badge::Changed);
        assert_eq!(rollup(Badge::Changed, Badge::Running), Badge::Running);
        assert_eq!(rollup(Badge::Running, Badge::Failed), Badge::Failed);
        assert_eq!(rollup(Badge::Failed, Badge::Planned), Badge::Failed);
    }

    #[test]
    fn glyphs_are_one_char_wide() {
        for b in [
            Badge::LeftOut,
            Badge::Planned,
            Badge::Running,
            Badge::Ok,
            Badge::Unknown,
            Badge::Changed,
            Badge::Failed,
        ] {
            assert_eq!(b.glyph().chars().count(), 1, "{b:?}");
        }
    }
}
