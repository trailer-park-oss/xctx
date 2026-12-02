/// What runs in a pane.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum PaneKind {
    /// An agent session.
    Agent,
    /// A shell.
    Shell,
    /// A web page.
    Browser,
}

impl PaneKind {
    /// The lower-case word for a pane of this kind, such as in a pane's title or a drag card's detail line.
    pub fn label(self) -> &'static str {
        match self {
            Self::Agent => "agent",
            Self::Shell => "shell",
            Self::Browser => "browser",
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn kind_labels() {
        assert_eq!(PaneKind::Agent.label(), "agent");
        assert_eq!(PaneKind::Shell.label(), "shell");
        assert_eq!(PaneKind::Browser.label(), "browser");
    }
}
