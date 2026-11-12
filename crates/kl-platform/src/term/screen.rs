//! Reading agent screens: is the input line empty?
//!
//! Claude Code draws `❯` + NBSP, then either what the person typed or a **dim** placeholder
//! (`Try "…"`). Codex uses `›`. With styled capture (tmux `-e`) the dim run tells placeholder from
//! text; plain capture (Terminal.app) falls back to the placeholder's shape.

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum InputLine {
    Empty,
    /// Someone typed this at the computer (or a menu is showing): do not paste over it.
    Text(String),
    /// No prompt found (agent starting, full-screen view…).
    Unknown,
}

const PROMPTS: [char; 2] = ['❯', '›'];

/// Visible characters of a styled line, with a flag per char: was it dim?
fn visible(line: &str) -> Vec<(char, bool)> {
    let mut out = Vec::new();
    let mut dim = false;
    let mut chars = line.chars().peekable();
    while let Some(c) = chars.next() {
        if c == '\x1b' {
            if chars.peek() == Some(&'[') {
                chars.next();
                let mut params = String::new();
                for p in chars.by_ref() {
                    if p.is_ascii_alphabetic() {
                        if p == 'm' {
                            for code in params.split(';') {
                                match code {
                                    "2" => dim = true,
                                    "" | "0" | "22" => dim = false,
                                    _ => {}
                                }
                            }
                        }
                        break;
                    }
                    params.push(p);
                }
            }
            continue;
        }
        out.push((c, dim));
    }
    out
}

fn is_rule(line: &str) -> bool {
    let t: String = visible(line).into_iter().map(|(c, _)| c).collect();
    let t = t.trim();
    !t.is_empty() && t.chars().all(|c| matches!(c, '─' | '━' | '═' | '-' | '╭' | '╮' | '╰' | '╯' | '│'))
}

/// Find the agent's input line near the bottom of `screen` and say whether it holds text.
pub fn input_line(screen: &str) -> InputLine {
    let mut lines: Vec<&str> = screen.lines().collect();
    // Tall terminals pad the capture with blank rows below a prompt drawn near the top.
    while lines.last().is_some_and(|l| visible(l).iter().all(|(c, _)| c.is_whitespace())) {
        lines.pop();
    }
    let start = lines.len().saturating_sub(20);
    let Some(at) = (start..lines.len()).rev().find(|&i| {
        let v = visible(lines[i]);
        v.iter().map(|(c, _)| *c).find(|c| !c.is_whitespace() && *c != '│').is_some_and(|c| PROMPTS.contains(&c))
    }) else {
        return InputLine::Unknown;
    };
    let styled = screen.contains('\x1b');
    let mut typed = String::new();
    let mut dim_only = true;
    for (n, line) in lines[at..].iter().enumerate() {
        if n > 0 && (is_rule(line) || line.trim().is_empty()) {
            break;
        }
        let mut v = visible(line);
        if n == 0 {
            let p = v.iter().position(|(c, _)| PROMPTS.contains(c)).unwrap_or(0);
            v.drain(..=p);
        }
        let v: Vec<_> = v.into_iter().filter(|(c, _)| *c != '│').collect();
        if v.iter().any(|(c, dim)| !c.is_whitespace() && *c != '\u{a0}' && !dim) {
            dim_only = false;
        }
        let text: String = v.into_iter().map(|(c, _)| if c == '\u{a0}' { ' ' } else { c }).collect();
        if n > 0 {
            typed.push('\n');
        }
        typed.push_str(if n > 0 { text.trim() } else { text.trim_end() });
    }
    let typed = typed.trim().to_string();
    if typed.is_empty() || (styled && dim_only) || (!styled && looks_like_placeholder(&typed)) {
        InputLine::Empty
    } else {
        InputLine::Text(typed)
    }
}

fn looks_like_placeholder(t: &str) -> bool {
    t.starts_with("Try \"") && t.ends_with('"') && !t.contains('\n')
}

#[cfg(test)]
mod tests {
    use super::*;

    const RULE: &str = "────────────────────────────────────────";

    fn claude(prompt_line: &str) -> String {
        format!("  ◐ medium · /effort\n{RULE}\n{prompt_line}\n{RULE}\n  Haiku 5.5 │ proj\n  ⏸ manual mode on\n")
    }

    #[test]
    fn claude_placeholder_is_empty() {
        // Captured from Claude Code 2.1.322 in tmux (`capture-pane -e`).
        let s = claude("\x1b[39m❯\u{a0}\x1b[2mTry \"write a test for smoke.sh\"\x1b[0m");
        assert_eq!(input_line(&s), InputLine::Empty);
        let plain = claude("❯\u{a0}Try \"write a test for smoke.sh\"");
        assert_eq!(input_line(&plain), InputLine::Empty, "Terminal.app: placeholder shape");
        assert_eq!(input_line(&claude("\x1b[39m❯\u{a0}")), InputLine::Empty);
    }

    #[test]
    fn claude_typed_text_is_seen() {
        let s = claude("\x1b[39m❯\u{a0}half typed words");
        assert_eq!(input_line(&s), InputLine::Text("half typed words".into()));
        let multi = format!("{RULE}\n❯\u{a0}line one\n  line two\n{RULE}\n");
        assert_eq!(input_line(&multi), InputLine::Text("line one\nline two".into()));
    }

    #[test]
    fn prompt_near_the_top_of_a_tall_screen() {
        let s = format!("{}{}", claude("\x1b[39m❯\u{a0}\x1b[2mTry \"x\"\x1b[0m"), "\n".repeat(40));
        assert_eq!(input_line(&s), InputLine::Empty);
    }

    #[test]
    fn menus_count_as_text_so_we_never_paste_into_them() {
        let s = " Do you want to proceed?\n ❯ 1. Yes\n   2. No\n\n Esc to cancel\n";
        assert!(matches!(input_line(s), InputLine::Text(t) if t.starts_with("1. Yes")));
    }

    #[test]
    fn codex_prompt_and_unknown() {
        assert_eq!(input_line("\n› \x1b[2mAsk Codex to do anything\x1b[0m\n\n  ⏎ send\n"), InputLine::Empty);
        assert_eq!(input_line("\n› fix it\n"), InputLine::Text("fix it".into()));
        assert_eq!(input_line("Loading…\n"), InputLine::Unknown);
    }
}
