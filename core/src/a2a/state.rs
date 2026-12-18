use super::model::TaskState;
use super::model::TaskState::*;

/// Whether a task may move from one state to another.
///
/// A2A names the classes (terminal, interrupted) and gives no table; this one
/// is Grimoire's (docs/a2a/05, section 2). `Working -> Working` is a progress
/// report, not a transition, and is allowed so that an agent can say it is
/// still going without changing anything.
pub(crate) fn allowed(from: TaskState, to: TaskState) -> bool {
    matches!(
        (from, to),
        (Submitted, Working | Rejected | Canceled | Failed)
            | (Working, Working | Completed | Failed | Canceled | InputRequired | AuthRequired)
            | (InputRequired, Working | Canceled | Failed)
            | (AuthRequired, Working | Canceled | Failed | Rejected)
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn terminal_states_have_no_exit() {
        for from in TaskState::ALL.into_iter().filter(|state| state.is_terminal()) {
            for to in TaskState::ALL {
                assert!(!allowed(from, to), "{from:?} -> {to:?}");
            }
        }
    }

    #[test]
    fn every_pair_matches_the_table() {
        let table: [(TaskState, &[TaskState]); 4] = [
            (Submitted, &[Working, Rejected, Canceled, Failed]),
            (Working, &[Working, Completed, Failed, Canceled, InputRequired, AuthRequired]),
            (InputRequired, &[Working, Canceled, Failed]),
            (AuthRequired, &[Working, Canceled, Failed, Rejected]),
        ];
        for from in TaskState::ALL {
            let expected = table.iter().find(|(state, _)| *state == from).map_or(&[][..], |(_, to)| to);
            for to in TaskState::ALL {
                assert_eq!(allowed(from, to), expected.contains(&to), "{from:?} -> {to:?}");
            }
        }
    }

    #[test]
    fn interrupted_states_cannot_complete_without_resuming() {
        assert!(!allowed(InputRequired, Completed));
        assert!(!allowed(AuthRequired, Completed));
        assert!(!allowed(Submitted, Completed));
    }
}
