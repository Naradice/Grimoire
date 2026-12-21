//! What runs without a person in an attempt. Nobody is there to answer, so whatever a provider would
//! ask is refused, except a shell command the person listed with the assignment.

/// An attempt carries at most this many commands, each at most this long.
pub(crate) const MAX_COMMANDS: usize = 20;
const MAX_COMMAND: usize = 200;

/// The characters no shell reads as anything but themselves inside a word, and the space between words.
/// Bash and PowerShell both read a command, so chaining, redirection, substitution, quoting, escaping,
/// globbing, variables and line breaks are all left out by naming only what is in.
fn plain(text: &str) -> bool {
    text.bytes().all(|b| b.is_ascii_alphanumeric() || b" _-./:=+".contains(&b))
}

/// `npm test` allows exactly that; `npm test *` also allows plain arguments after it.
fn parts(entry: &str) -> (&str, bool) {
    entry.strip_suffix(" *").map_or((entry, false), |prefix| (prefix, true))
}

pub(crate) fn valid_entry(entry: &str) -> bool {
    let (command, _) = parts(entry);
    !command.is_empty() && entry.len() <= MAX_COMMAND && command.trim() == command && plain(command)
}

/// Whether the whole command is one the entries allow. Nothing is trimmed or normalised.
pub(crate) fn command_allowed(entries: &[String], command: &str) -> bool {
    entries.iter().filter(|entry| valid_entry(entry)).any(|entry| {
        let (allowed, open) = parts(entry);
        command == allowed
            || (open && command.strip_prefix(allowed).is_some_and(|rest| rest.starts_with(' ') && plain(rest)))
    })
}

/// Whether a tool call of an attempt is one of the listed commands.
pub(crate) fn tool_allowed(entries: &[String], tool: &str, input: &serde_json::Value) -> bool {
    matches!(tool, "Bash" | "PowerShell")
        && input["dangerouslyDisableSandbox"] != true
        && input["command"].as_str().is_some_and(|command| command_allowed(entries, command))
}

/// What the agent is told with a refusal, so that it does not try the same again in another shape.
pub(crate) fn refusal(entries: &[String]) -> String {
    let base = "No one is here to approve this, so it is refused.";
    if entries.is_empty() {
        return format!("{base} Go on without it, or report that you cannot.");
    }
    format!(
        "{base} Only these commands run without approval, each written exactly so, alone, with no pipes, \
         redirection, quotes or variables (a trailing * stands for plain arguments): {}. Otherwise go on \
         without it, or report that you cannot.",
        entries.join(" | ")
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn list(entries: &[&str]) -> Vec<String> {
        entries.iter().map(|e| (*e).to_owned()).collect()
    }

    #[test]
    fn an_entry_allows_the_whole_command_and_with_a_star_plain_arguments() {
        let exact = list(&["npm test"]);
        assert!(command_allowed(&exact, "npm test"));
        for other in ["npm test -- -u", "npm  test", " npm test", "npm test ", "npm", "npm testx", "NPM test"] {
            assert!(!command_allowed(&exact, other), "{other:?}");
        }
        let open = list(&["npm test *"]);
        for command in ["npm test", "npm test -- packages/a/x.test.ts", "npm test --run=a+b:c"] {
            assert!(command_allowed(&open, command), "{command:?}");
        }
        for other in ["npm testx", "npm tes", "npm run build", "x npm test"] {
            assert!(!command_allowed(&open, other), "{other:?}");
        }
    }

    #[test]
    fn nothing_a_shell_reads_as_more_than_a_word_gets_through() {
        let open = list(&["npm test *"]);
        for rest in [
            "&& rm -rf x", "; rm x", "& rm x", "| sh", "|| sh", "> out", ">> out", "< in", "2>&1", "$(rm x)",
            "`rm x`", "${HOME}", "$env:PATH", "\n rm x", "\r\nrm x", "a\trm", "\"a\"", "'a'", "a\\ b", "(rm x)",
            "{ rm x }", "@(rm x)", "@args", "a,b", "--% x", "%PATH%", "*", "a?", "[a]", "~", "#c", "!!", "^|",
            "\u{2014}x", "\u{201c}a\u{201d}", "a\u{3000}b", "a\0",
        ] {
            let command = format!("npm test {rest}");
            assert!(!command_allowed(&open, &command), "{command:?}");
        }
        for command in ["npm test\nrm x", "npm test;rm x", "npm test&&rm x", "npm test|sh", "npm test>x"] {
            assert!(!command_allowed(&open, command), "{command:?}");
            assert!(!command_allowed(&list(&["npm test"]), command), "{command:?}");
        }
    }

    #[test]
    fn an_entry_that_is_not_a_plain_command_allows_nothing() {
        for entry in ["", " ", "*", " *", "a*", "npm * test", "a && b", "a | b", "echo $X", " a", "a ", "a\nb"] {
            assert!(!valid_entry(entry), "{entry:?}");
            assert!(!command_allowed(&list(&[entry]), entry), "{entry:?}");
        }
        assert!(valid_entry("./gradlew test *") && valid_entry("python -m pytest"));
        assert!(!valid_entry(&"a".repeat(MAX_COMMAND + 1)));
    }

    #[test]
    fn only_a_shell_tool_runs_a_listed_command() {
        let entries = list(&["npm test"]);
        let input = json!({ "command": "npm test", "description": "run" });
        assert!(tool_allowed(&entries, "Bash", &input) && tool_allowed(&entries, "PowerShell", &input));
        assert!(!tool_allowed(&entries, "Write", &input));
        assert!(!tool_allowed(&entries, "Monitor", &input));
        assert!(!tool_allowed(&entries, "Bash", &json!({ "command": ["npm test"] })));
        assert!(!tool_allowed(&entries, "Bash", &json!({ "command": "npm test", "dangerouslyDisableSandbox": true })));
    }
}
