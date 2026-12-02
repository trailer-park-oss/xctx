//! The words omp uses for states and kinds, as enums. Each keeps a value it does not know in an `Other` arm with
//! omp's spelling, so a newer omp never breaks decoding, and compares equal to its spelling (`status == "done"`).

/// An enum over omp's spellings with an `Other(String)` arm, `as_str`, `parse`, `From<&str>` and comparison with
/// a `&str`.
macro_rules! wire_enum {
    (
        $(#[$meta:meta])*
        pub enum $name:ident {
            $($(#[$vmeta:meta])* $variant:ident = $wire:literal,)*
        }
    ) => {
        $(#[$meta])*
        #[derive(Debug, Clone, PartialEq, Eq, Hash)]
        pub enum $name {
            $($(#[$vmeta])* $variant,)*
            /// A value this version does not know, as omp spelled it.
            Other(String),
        }

        impl $name {
            /// omp's spelling.
            pub fn as_str(&self) -> &str {
                match self {
                    $(Self::$variant => $wire,)*
                    Self::Other(other) => other,
                }
            }

            /// Read omp's spelling; anything unknown is kept as `Other`.
            pub fn parse(wire: &str) -> Self {
                match wire {
                    $($wire => Self::$variant,)*
                    other => Self::Other(other.to_owned()),
                }
            }
        }

        impl From<&str> for $name {
            fn from(wire: &str) -> Self {
                Self::parse(wire)
            }
        }

        impl std::fmt::Display for $name {
            fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
                f.write_str(self.as_str())
            }
        }

        impl PartialEq<str> for $name {
            fn eq(&self, other: &str) -> bool {
                self.as_str() == other
            }
        }

        impl PartialEq<&str> for $name {
            fn eq(&self, other: &&str) -> bool {
                self.as_str() == *other
            }
        }
    };
}

pub(crate) use wire_enum;

wire_enum! {
    /// Where a todo item is.
    pub enum TodoStatus {
        /// Not started.
        Pending = "pending",
        /// Being worked on.
        InProgress = "in_progress",
        /// Done.
        Completed = "completed",
        /// Given up.
        Abandoned = "abandoned",
    }
}

impl TodoStatus {
    /// Whether nothing is left to do on it (completed or abandoned).
    pub fn is_done(&self) -> bool {
        matches!(self, TodoStatus::Completed | TodoStatus::Abandoned)
    }

    /// Whether it is being worked on now.
    pub fn is_active(&self) -> bool {
        *self == TodoStatus::InProgress
    }
}

wire_enum! {
    /// Where a subagent is.
    #[derive(Default)]
    pub enum SubagentStatus {
        /// Started, no progress yet.
        #[default]
        Started = "started",
        /// Working.
        Running = "running",
        /// Finished its assignment.
        Completed = "completed",
        /// Stopped on an error.
        Failed = "failed",
        /// Cancelled.
        Aborted = "aborted",
    }
}

impl SubagentStatus {
    /// Whether it still works (and can be cancelled or steered).
    pub fn is_active(&self) -> bool {
        matches!(self, SubagentStatus::Started | SubagentStatus::Running)
    }

    /// Whether it has ended, however it ended.
    pub fn is_done(&self) -> bool {
        matches!(
            self,
            SubagentStatus::Completed | SubagentStatus::Failed | SubagentStatus::Aborted
        )
    }

    /// Whether it ended without finishing (failed or aborted).
    pub fn is_failure(&self) -> bool {
        matches!(self, SubagentStatus::Failed | SubagentStatus::Aborted)
    }
}

wire_enum! {
    /// Where a side question (`btw`) is.
    pub enum BtwStatus {
        /// Being answered.
        Running = "running",
        /// Answered.
        Done = "done",
        /// Cancelled.
        Cancelled = "cancelled",
        /// Failed.
        Error = "error",
    }
}

impl BtwStatus {
    /// Whether the answer is still coming.
    pub fn is_active(&self) -> bool {
        *self == BtwStatus::Running
    }

    /// Whether it has ended, however it ended.
    pub fn is_done(&self) -> bool {
        matches!(
            self,
            BtwStatus::Done | BtwStatus::Cancelled | BtwStatus::Error
        )
    }
}

wire_enum! {
    /// Why an assistant message stopped.
    pub enum StopReason {
        /// It said what it had to say.
        Stop = "stop",
        /// It called tools.
        ToolUse = "toolUse",
        /// It ran out of output tokens.
        Length = "length",
        /// The provider failed.
        Error = "error",
        /// The user stopped it.
        Aborted = "aborted",
    }
}

impl StopReason {
    /// Whether the message ended because something went wrong or the user stopped it.
    pub fn is_failure(&self) -> bool {
        matches!(self, StopReason::Error | StopReason::Aborted)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn spellings_round_trip_and_unknown_ones_are_kept() {
        assert_eq!(TodoStatus::parse("in_progress"), TodoStatus::InProgress);
        assert_eq!(TodoStatus::InProgress.as_str(), "in_progress");
        let odd = SubagentStatus::parse("paused");
        assert_eq!(odd, SubagentStatus::Other("paused".into()));
        assert_eq!(odd, "paused");
        assert!(!odd.is_active() && !odd.is_done());
        assert_eq!(StopReason::from("toolUse"), StopReason::ToolUse);
        assert_eq!(BtwStatus::Cancelled.to_string(), "cancelled");
    }

    #[test]
    fn helpers_group_the_states() {
        assert!(TodoStatus::Abandoned.is_done() && !TodoStatus::Pending.is_done());
        assert!(TodoStatus::InProgress.is_active());
        assert!(SubagentStatus::Started.is_active() && SubagentStatus::Aborted.is_failure());
        assert!(SubagentStatus::Completed.is_done() && !SubagentStatus::Completed.is_failure());
        assert!(BtwStatus::Running.is_active() && BtwStatus::Error.is_done());
        assert!(StopReason::Aborted.is_failure() && !StopReason::ToolUse.is_failure());
    }
}
