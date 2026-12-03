//! A transient status message ([`StatusBanner`]) and the [`keycap`] chip ([`Keycap`] with a given theme).

use std::time::Duration;

use gpui::SharedString;

use crate::components::Keycap;
use crate::theme::Theme;

/// What a [`StatusBanner`] reports.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum BannerKind {
    /// Something finished or changed; clears itself.
    Info,
    /// Something failed; stays until dismissed.
    Error,
}

/// A transient message in the status bar, such as "pushed space/fix-retry" or a git error.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StatusBanner {
    /// What the message reports.
    pub kind: BannerKind,
    /// The message.
    pub message: SharedString,
    /// The label of a button that acts on the message; a banner with one stays until it is dismissed.
    pub action: Option<SharedString>,
}

impl StatusBanner {
    /// How long an info message stays before the app should clear it.
    pub const INFO_TIMEOUT: Duration = Duration::from_secs(4);

    /// An info message.
    pub fn info(message: impl Into<SharedString>) -> Self {
        Self {
            kind: BannerKind::Info,
            message: message.into(),
            action: None,
        }
    }

    /// An info message with a button labelled `action`.
    pub fn offer(message: impl Into<SharedString>, action: impl Into<SharedString>) -> Self {
        Self {
            action: Some(action.into()),
            ..Self::info(message)
        }
    }

    /// An error message.
    pub fn error(message: impl Into<SharedString>) -> Self {
        Self {
            kind: BannerKind::Error,
            message: message.into(),
            action: None,
        }
    }

    /// How long after showing it the app should clear this banner: [`StatusBanner::INFO_TIMEOUT`] for info,
    /// `None` for errors and for messages with a button, which stay until the user dismisses them.
    pub fn auto_clear_after(&self) -> Option<Duration> {
        match self.kind {
            BannerKind::Info if self.action.is_none() => Some(Self::INFO_TIMEOUT),
            _ => None,
        }
    }
}

/// A key chord such as `⌘K` drawn as a [`crate::KeycapSize::Compact`] [`Keycap`] in `theme`'s colours. Shared by the
/// status line, the title bar and the Roster.
pub fn keycap(keys: impl Into<SharedString>, theme: &Theme) -> gpui::Div {
    Keycap::new(keys).into_div(theme)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn info_clears_itself_and_errors_stay() {
        assert_eq!(
            StatusBanner::info("pushed").auto_clear_after(),
            Some(StatusBanner::INFO_TIMEOUT)
        );
        assert_eq!(StatusBanner::error("push failed").auto_clear_after(), None);
        assert_eq!(StatusBanner::error("x").kind, BannerKind::Error);
        assert_eq!(
            StatusBanner::offer("set up?", "Set up").auto_clear_after(),
            None
        );
    }
}
