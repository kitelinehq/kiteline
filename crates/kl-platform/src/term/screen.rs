//! Reading agent screens: is the input line empty?
//!
//! Claude Code draws `❯` + NBSP, then either what the person typed or a **dim** placeholder
//! (`Try "…"`). Codex uses `›`. With styled capture (tmux `-e`) the dim run tells placeholder from
//! text; plain capture (Terminal.app) falls back to the placeholder's shape.

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum InputLine {
    Empty,
    /// Someone typed this at the computer: do not paste over it.
    Text(String),
    /// A numbered selection menu (`❯ 1. Yes` / `  2. No`), e.g. "Do you trust this folder?": the person
    /// has to answer it first.
    Menu,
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
    if is_menu(&lines, at, &typed) {
        return InputLine::Menu;
    }
    if typed.is_empty() || (styled && dim_only) || (!styled && looks_like_placeholder(&typed)) {
        InputLine::Empty
    } else {
        InputLine::Text(typed)
    }
}

/// `1. ` … `9. ` at the start of a line.
fn numbered(t: &str) -> bool {
    let b = t.trim_start().as_bytes();
    b.len() > 3 && b[0].is_ascii_digit() && b[0] != b'0' && b[1] == b'.' && b[2] == b' '
}

/// Column of the first `N. ` on a line (after a prompt character, if any), counting visible characters.
fn number_column(line: &str) -> Option<usize> {
    let v: Vec<char> = visible(line).into_iter().map(|(c, _)| if c == '\u{a0}' { ' ' } else { c }).collect();
    let start = v.iter().position(|c| !c.is_whitespace() && *c != '│' && !PROMPTS.contains(c))?;
    let rest: String = v[start..].iter().collect();
    numbered(&rest).then_some(start)
}

/// A numbered selection menu: the prompt line is option `N. ` and another option sits one or two lines
/// above or below it, its number in the same column. Never inside the agent's input box (a rule right
/// above the prompt line): there `1. …` / `2. …` is a draft typed at the desk.
fn is_menu(lines: &[&str], at: usize, typed: &str) -> bool {
    if !numbered(typed) || at > 0 && is_rule(lines[at - 1]) {
        return false;
    }
    let Some(col) = number_column(lines[at]) else { return false };
    let near = at.saturating_sub(2)..(at + 3).min(lines.len());
    near.filter(|&i| i != at).any(|i| number_column(lines[i]) == Some(col))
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
    fn numbered_menus_are_menus_never_desk_typing() {
        let s = " Do you want to proceed?\n ❯ 1. Yes\n   2. No\n\n Esc to cancel\n";
        assert_eq!(input_line(s), InputLine::Menu);
        // Claude Code's folder-trust screen, cursor on the second option, styled capture.
        let trust = " Do you trust the files in this folder?\n\n   1. Yes, proceed\n \x1b[36m❯\u{a0}2. No, exit\x1b[0m\n\n Enter to confirm · Esc to exit\n";
        assert_eq!(input_line(trust), InputLine::Menu);
        // Codex's prompt character.
        assert_eq!(input_line("\n› 1. Yes, allow Codex to work in this folder\n  2. No, quit\n"), InputLine::Menu);
        // Numbered lines typed at the desk are text, not a menu.
        assert_eq!(input_line("\n❯\u{a0}1. fix the bug\n"), InputLine::Text("1. fix the bug".into()));
        assert_eq!(input_line("\n❯\u{a0}2024. a year\n  2. x\n"), InputLine::Text("2024. a year\n2. x".into()));
        let draft = format!("{RULE}\n❯\u{a0}1. fix the bug\n  2. add a test\n{RULE}\n");
        assert_eq!(input_line(&draft), InputLine::Text("1. fix the bug\n2. add a test".into()), "a numbered draft in the input box");
        assert_eq!(input_line("\n❯\u{a0}1. fix\n      2. x\n"), InputLine::Text("1. fix\n2. x".into()), "not the same column");
        assert_eq!(input_line("\n❯\u{a0}1. a\n  b\n  c\n  2. d\n"), InputLine::Text("1. a\nb\nc\n2. d".into()), "too far apart");
    }

    #[test]
    fn codex_prompt_and_unknown() {
        assert_eq!(input_line("\n› \x1b[2mAsk Codex to do anything\x1b[0m\n\n  ⏎ send\n"), InputLine::Empty);
        assert_eq!(input_line("\n› fix it\n"), InputLine::Text("fix it".into()));
        assert_eq!(input_line("Loading…\n"), InputLine::Unknown);
    }
}
