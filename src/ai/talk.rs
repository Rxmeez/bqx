//! A conversation of many steps with one model. Claude's CLI keeps a single
//! process for all of it, so that each step costs what is new: the rest comes
//! from the cache of the model, at a twentieth of the price. The others are
//! sent everything again.
use super::{Ai, ChatMsg, CliChunk, Provider, Spent, cost, format_cli_transcript, parse_claude_stream_line};
use anyhow::{Context, Result, bail};
use serde_json::json;
use std::process::Stdio;
use std::time::Duration;
use tokio::io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader, Lines};
use tokio::process::{Child, ChildStdin, ChildStdout, Command};

pub struct Talk<'a> {
    ai: &'a Ai,
    model: String,
    system: String,
    msgs: Vec<ChatMsg>,
    /// Characters a model on this machine has room for.
    room: Option<usize>,
    live: Option<Live>,
}

impl<'a> Talk<'a> {
    pub fn new(ai: &'a Ai, model: &str, system: String, history: &[ChatMsg]) -> Self {
        Self { ai, model: model.into(), system, msgs: history.to_vec(), room: ai.is_local().then_some(30_000), live: None }
    }

    /// Says something and streams the answer.
    pub async fn say(&mut self, text: &str, mut on: impl FnMut(&str), mut think: impl FnMut(&str)) -> Result<String> {
        self.msgs.push(ChatMsg::user(text));
        let out = if self.ai.provider() == Provider::ClaudeCli {
            let first = self.live.is_none();
            if first {
                self.live = Some(Live::start("claude", &self.ai.claude_args(&self.model, &self.system, true))?);
            }
            let text = if first { format_cli_transcript(&self.msgs) } else { text.to_string() };
            let live = self.live.as_mut().context("no conversation")?;
            let (out, spent) = live.say(&text, &mut on, &mut think).await?;
            self.ai.charge(spent);
            out
        } else {
            self.forget();
            self.ai.chat_messages_stream(&self.model, &self.system, &self.msgs, 0.1, &mut on, &mut think).await?
        };
        self.msgs.push(ChatMsg::assistant(out.clone()));
        Ok(out)
    }

    /// Shortens the oldest messages once there is no room for all.
    fn forget(&mut self) {
        let Some(room) = self.room else { return };
        let mut size: usize = self.msgs.iter().map(|m| m.content.len()).sum();
        // The question and the newest results stay.
        let first = self.msgs.iter().rposition(|m| m.content.contains("Request: ")).unwrap_or(0);
        let last = self.msgs.len().saturating_sub(3);
        for (i, m) in self.msgs.iter_mut().enumerate().take(last) {
            if size <= room {
                return;
            }
            if i != first && m.content.len() > 400 {
                size -= m.content.len();
                m.content.truncate(m.content.floor_char_boundary(300));
                m.content += "\n[the rest was dropped to make room]";
                size += m.content.len();
            }
        }
    }
}

/// A CLI that answers one line of JSON after the other.
struct Live {
    _child: Child,
    stdin: ChildStdin,
    lines: Lines<BufReader<ChildStdout>>,
    err: tokio::task::JoinHandle<String>,
    /// The CLI says what the whole conversation cost so far.
    usd: f64,
}

impl Live {
    fn start(bin: &str, args: &[String]) -> Result<Self> {
        let mut child = Command::new(bin)
            .args(args)
            .envs(super::CLI_ENV)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .kill_on_drop(true)
            .spawn()
            .with_context(|| format!("Could not start `{bin}`"))?;
        let (stdin, stdout, mut stderr) = (child.stdin.take().context("no input")?, child.stdout.take().context("no output")?, child.stderr.take().context("no output")?);
        let err = tokio::spawn(async move {
            let mut s = String::new();
            _ = stderr.read_to_string(&mut s).await;
            s
        });
        Ok(Self { _child: child, stdin, lines: BufReader::new(stdout).lines(), err, usd: 0.0 })
    }

    async fn say(&mut self, text: &str, mut on: impl FnMut(&str), mut think: impl FnMut(&str)) -> Result<(String, Spent)> {
        let line = format!("{}\n", json!({"type": "user", "message": {"role": "user", "content": text}}));
        // When this fails the program has ended, and its last words say why.
        _ = self.stdin.write_all(line.as_bytes()).await;
        _ = self.stdin.flush().await;
        let (mut out, mut streamed) = (String::new(), false);
        // Thinking hard can be silent for minutes.
        while let Some(line) = tokio::time::timeout(Duration::from_secs(300), self.lines.next_line()).await.context("Claude has said nothing for five minutes")?? {
            match parse_claude_stream_line(&line, streamed)? {
                Some(CliChunk::Delta(t)) => {
                    streamed = true;
                    out.push_str(&t);
                    on(&t);
                }
                Some(CliChunk::Thinking(t)) => think(&t),
                Some(CliChunk::Full(t)) => {
                    on(&t);
                    (out, streamed) = (t, true);
                }
                None => {}
            }
            if line.contains("\"type\":\"result\"") {
                let mut s = cost::read(Provider::ClaudeCli, "", &line).unwrap_or_default();
                if !s.unpriced {
                    let all = s.usd;
                    s.usd = (all - self.usd).max(0.0);
                    self.usd = all;
                }
                if out.trim().is_empty() {
                    bail!("Claude returned an empty answer");
                }
                return Ok((out, s));
            }
        }
        let e = (&mut self.err).await.unwrap_or_default();
        bail!("{}", e.trim().lines().last().unwrap_or("`claude` ended without an answer"))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A program that answers like Claude's CLI, with a price that adds up.
    #[tokio::test]
    async fn one_process_answers_step_after_step() {
        let script = r#"n=0; while read -r line; do n=$((n+1))
echo '{"type":"stream_event","event":{"type":"content_block_delta","delta":{"type":"text_delta","text":"answer '$n'"}}}'
echo '{"type":"result","result":"answer '$n'","total_cost_usd":0.0'$n',"usage":{"input_tokens":5,"output_tokens":1}}'
done"#;
        let mut l = Live::start("sh", &["-c".into(), script.into()]).unwrap();
        let mut heard = String::new();
        let (a, s) = l.say("one\ntwo lines", |t| heard += t, |_| {}).await.unwrap();
        assert_eq!((a.as_str(), heard.as_str(), s.usd), ("answer 1", "answer 1", 0.01));
        let (b, s) = l.say("two", |_| {}, |_| {}).await.unwrap();
        assert_eq!(b, "answer 2");
        assert!((s.usd - 0.01).abs() < 1e-9, "only what this step added: {s:?}");
    }

    #[tokio::test]
    async fn says_why_a_program_ended() {
        let mut l = Live::start("sh", &["-c".into(), "echo 'usage limit reached' >&2".into()]).unwrap();
        assert_eq!(l.say("hi", |_| {}, |_| {}).await.unwrap_err().to_string(), "usage limit reached");
    }

    #[test]
    fn a_small_model_forgets_the_oldest_results() {
        let ai = Ai::new("http://localhost:11434");
        let mut t = Talk::new(&ai, "m", String::new(), &[]);
        t.msgs = vec![ChatMsg::user(format!("{} Request: x", "s".repeat(9000)))];
        (0..5).for_each(|i| t.msgs.extend([ChatMsg::assistant("ok"), ChatMsg::user(format!("{i}{}", "r".repeat(8000)))]));
        t.forget();
        assert!(t.msgs.iter().map(|m| m.content.len()).sum::<usize>() <= 30_000);
        assert!(t.msgs[0].content.ends_with("Request: x") && t.msgs[10].content.len() > 8000 && t.msgs[2].content.ends_with("room]"));
    }
}
