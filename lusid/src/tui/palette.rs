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
    /// Resolved with no change, and not as wanted: the machine is not
    /// booted, and the run leaves what the atom wants of a running one.
    LeftOffline,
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
            Badge::LeftOffline => "–",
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
            Badge::LeftOffline => Style::default().fg(Color::Cyan),
            Badge::Unknown => Style::default().fg(Color::Magenta),
            Badge::Changed => Style::default().fg(Color::Yellow),
            Badge::Failed => Style::default().fg(Color::Red).add_modifier(Modifier::BOLD),
        }
    }
}

/// Merge two child badges into a single parent rollup, applied repeatedly
/// across a branch's children to derive the branch badge. Precedence:
/// `Failed > Running > Changed > Unknown > LeftOffline > Ok > Planned > LeftOut`.
pub fn rollup(a: Badge, b: Badge) -> Badge {
    use Badge::*;
    let rank = |x: Badge| match x {
        Failed => 7,
        Running => 6,
        Changed => 5,
        Unknown => 4,
        LeftOffline => 3,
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
        assert_eq!(rollup(Badge::Ok, Badge::LeftOffline), Badge::LeftOffline);
        assert_eq!(rollup(Badge::LeftOffline, Badge::Unknown), Badge::Unknown);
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
            Badge::LeftOffline,
            Badge::Unknown,
            Badge::Changed,
            Badge::Failed,
        ] {
            assert_eq!(b.glyph().chars().count(), 1, "{b:?}");
        }
    }
}
