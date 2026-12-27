//! Desktop notifications. The terminal shows them where it can: that works over
//! SSH, and a click leads back to it. Otherwise the system is asked.
use std::io::Write;
use std::process::{Command, Stdio};

#[derive(Debug, PartialEq)]
enum Way {
    /// `OSC 777`, with a title of its own.
    Titled,
    /// `OSC 9`, one line of text.
    Plain,
    System,
    Bell,
}

fn way(program: &str, term: &str, remote: bool) -> Way {
    // Only the kind of terminal survives SSH, not its name.
    let is = |n: &str| program.eq_ignore_ascii_case(n) || term == format!("xterm-{}", n.to_lowercase());
    if program == "tmux" || term.starts_with("tmux") || term.starts_with("screen") {
        // It would swallow the sequence.
        if remote { Way::Bell } else { Way::System }
    } else if is("rex") || is("ghostty") || is("wezterm") {
        Way::Titled
    } else if is("kitty") || program == "iTerm.app" {
        Way::Plain
    } else if remote {
        Way::Bell
    } else {
        Way::System
    }
}

/// Text from a server must not end the sequence it is part of.
fn clean(s: &str) -> String {
    s.chars().map(|c| if c.is_control() { ' ' } else { c }).collect()
}

fn sequence(w: &Way, title: &str, body: &str) -> Option<String> {
    let (title, body) = (clean(title), clean(body));
    match w {
        Way::Titled => Some(format!("\x1b]777;notify;{};{body}\x1b\\", title.replace(';', ","))),
        Way::Plain => Some(format!("\x1b]9;{title}: {body}\x1b\\")),
        Way::Bell => Some("\x07".into()),
        Way::System => None,
    }
}

/// Call this between frames, as it may write to the terminal.
pub fn send(title: &str, body: &str) {
    let var = |n: &str| std::env::var(n).unwrap_or_default();
    let way = way(&var("TERM_PROGRAM"), &var("TERM"), std::env::var_os("SSH_CONNECTION").is_some());
    if let Some(s) = sequence(&way, title, body) {
        let mut out = std::io::stdout();
        _ = out.write_all(s.as_bytes()).and_then(|()| out.flush());
        return;
    }
    let (title, body) = (clean(title), clean(body));
    // Starting a program can take a moment, and it has to be waited for.
    std::thread::spawn(move || {
        let mut c = if cfg!(target_os = "macos") {
            // The text is an argument, never part of the script.
            let mut c = Command::new("osascript");
            c.args(["-e", "on run a", "-e", "display notification (item 2 of a) with title (item 1 of a)", "-e", "end run", "--"]);
            c
        } else {
            let mut c = Command::new("notify-send");
            c.args(["--app-name=bqx", "--"]);
            c
        };
        _ = c.args([title, body]).stdin(Stdio::null()).stdout(Stdio::null()).stderr(Stdio::null()).status();
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn each_terminal_gets_what_it_understands() {
        assert_eq!(way("rex", "xterm-256color", false), Way::Titled);
        assert_eq!(way("", "xterm-ghostty", true), Way::Titled);
        assert_eq!(way("iTerm.app", "xterm-256color", false), Way::Plain);
        assert_eq!(way("Apple_Terminal", "xterm-256color", false), Way::System);
        assert_eq!(way("tmux", "tmux-256color", false), Way::System);
        assert_eq!(way("", "xterm-256color", true), Way::Bell);
    }

    #[test]
    fn a_message_cannot_break_out() {
        let s = sequence(&Way::Titled, "a;b\x1b\\", "x\x07\x1b]52;c;aGk=\x07\ny").unwrap();
        assert_eq!(s, "\x1b]777;notify;a,b \\;x  ]52;c;aGk=  y\x1b\\");
    }
}
