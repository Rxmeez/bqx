//! bqx: a BigQuery terminal client.
mod ai;
mod app;
mod bq;
mod catalog;
mod config;
mod editor;
mod export;
mod grid;
mod notify;
mod sql;
mod store;
mod ui;
mod update;
mod util;
mod values;

use anyhow::Result;
use app::{App, Msg};
use ratatui::crossterm::{event, execute, terminal};
use std::io::{Write, stdout};
use std::sync::mpsc;
use std::time::Instant;

#[global_allocator]
static ALLOC: mimalloc::MiMalloc = mimalloc::MiMalloc;

const USAGE: &str = "bqx: a BigQuery terminal client

Usage: bqx [options] [file.csv|file.tsv|file.parquet|file.sql]
       bqx update    install the latest version from the main branch

  -p, --project=<id>   open in this Google Cloud project
      --config         write a default config file and print its path
  -h, --help           show this help
  -V, --version        show the version and the commit it was built from

Credentials come from: gcloud auth application-default login
Press F1 inside the app for keyboard shortcuts.";

struct Args {
    project: Option<String>,
    file: Option<std::path::PathBuf>,
}

fn args(mut it: impl Iterator<Item = String>) -> Result<Option<Args>> {
    let mut a = Args { project: None, file: None };
    let project = |v: Option<&str>| v.map(str::trim).filter(|v| !v.is_empty() && !v.starts_with('-')).map(String::from).ok_or_else(|| anyhow::anyhow!("--project needs a project id, as in --project=my-project"));
    while let Some(s) = it.next() {
        match s.as_str() {
            "-h" | "--help" => {
                println!("{USAGE}");
                return Ok(None);
            }
            "-V" | "--version" => {
                println!("bqx {}", env!("BQX_VERSION"));
                return Ok(None);
            }
            "update" => {
                update::run()?;
                return Ok(None);
            }
            "--config" => {
                println!("{}", config::Config::write_default()?.display());
                return Ok(None);
            }
            "-p" | "--project" => a.project = Some(project(it.next().as_deref())?),
            s if s.starts_with("--project=") || s.starts_with("-p=") => a.project = Some(project(s.split_once('=').map(|x| x.1))?),
            s if s.starts_with('-') => anyhow::bail!("Unknown option {s}\n\n{USAGE}"),
            s => a.file = Some(s.into()),
        }
    }
    Ok(Some(a))
}

fn main() -> Result<()> {
    let Some(args) = args(std::env::args().skip(1))? else { return Ok(()) };
    let cfg = config::Config::load()?;
    let store = store::Store::open(&config::data_dir())?;
    let rt = tokio::runtime::Builder::new_multi_thread().worker_threads(4).enable_all().build()?;
    let (tx, rx) = mpsc::channel();
    let mut app = App::new(cfg, store, rt.handle().clone(), tx.clone())?;
    app.use_config_file(config::config_path());
    if let Some(p) = &args.project {
        app.open_in(p);
    }
    if let Some(f) = &args.file {
        if f.extension().is_some_and(|e| e == "sql") {
            let name = f.file_stem().map(|s| s.to_string_lossy().into_owned());
            app.new_query(&std::fs::read_to_string(f)?, name);
        } else {
            app.open_file(f)?;
        }
    }
    let mut term = ratatui::init();
    enter(app.cfg.mouse)?;
    let res = run(&mut term, &mut app, rx, tx);
    leave();
    ratatui::restore();
    app.save_tabs();
    // Do not wait for requests that are still in flight.
    rt.shutdown_background();
    res
}

fn enter(mouse: bool) -> Result<()> {
    let hook = std::panic::take_hook();
    std::panic::set_hook(Box::new(move |i| {
        leave();
        hook(i);
    }));
    execute!(stdout(), event::EnableBracketedPaste, event::EnableFocusChange, terminal::SetTitle("bqx"))?;
    if mouse {
        execute!(stdout(), event::EnableMouseCapture)?;
    }
    // Tells Ctrl+Enter apart from Enter where the terminal supports it. Others
    // ignore the sequence; asking first can stall startup for two seconds.
    execute!(stdout(), event::PushKeyboardEnhancementFlags(event::KeyboardEnhancementFlags::DISAMBIGUATE_ESCAPE_CODES))?;
    Ok(())
}

fn leave() {
    let _ = execute!(stdout(), event::PopKeyboardEnhancementFlags, event::DisableMouseCapture, event::DisableFocusChange, event::DisableBracketedPaste);
}

/// Says so when the config file changed. Looking twice a second is cheap, needs
/// no system service, and works however an editor replaces the file.
fn watch(path: std::path::PathBuf, tx: mpsc::Sender<Msg>) {
    let look = |p: &std::path::Path| std::fs::metadata(p).ok().map(|m| (m.modified().ok(), m.len()));
    let mut seen = look(&path);
    let nap = |ms| std::thread::sleep(std::time::Duration::from_millis(ms));
    std::thread::spawn(move || {
        loop {
            nap(500);
            let now = look(&path);
            if now == seen {
                continue;
            }
            // Half a file is worse than a moment's wait.
            nap(100);
            if look(&path) == now {
                seen = now;
                if seen.is_some() && tx.send(Msg::ConfigChanged).is_err() {
                    return;
                }
            }
        }
    });
}

fn run(term: &mut ratatui::DefaultTerminal, app: &mut App, rx: mpsc::Receiver<Msg>, tx: mpsc::Sender<Msg>) -> Result<()> {
    draw(term, app)?;
    app.boot();
    watch(config::config_path(), tx.clone());
    let mut mouse = app.cfg.mouse;
    std::thread::spawn(move || {
        while let Ok(e) = event::read() {
            if tx.send(app::keys::wrap(e)).is_err() {
                break;
            }
        }
    });
    while !app.quit {
        // Block until something happens or a timer is due: idle costs nothing.
        let first = match app.next_deadline() {
            Some(d) => rx.recv_timeout(d.saturating_duration_since(Instant::now())).ok(),
            None => Some(rx.recv()?),
        };
        // A timer fired: spinners and toasts need a frame.
        app.redraw |= first.is_none();
        // Drain the queue so bursts of input or pages cost one redraw.
        for m in first.into_iter().chain(rx.try_iter().take(256)) {
            app.update(m);
        }
        app.tick();
        if mouse != app.cfg.mouse {
            mouse = app.cfg.mouse;
            if mouse { execute!(stdout(), event::EnableMouseCapture)? } else { execute!(stdout(), event::DisableMouseCapture)? }
        }
        if app.redraw {
            draw(term, app)?;
            app.redraw = false;
        }
        for (title, body) in app.notices.drain(..) {
            notify::send(&title, &body);
        }
    }
    Ok(())
}

fn draw(term: &mut ratatui::DefaultTerminal, app: &mut App) -> Result<()> {
    execute!(stdout(), terminal::BeginSynchronizedUpdate)?;
    term.draw(|f| ui::draw(f, app))?;
    execute!(stdout(), terminal::EndSynchronizedUpdate)?;
    stdout().flush()?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::args;

    #[test]
    fn a_project_can_be_given_in_every_usual_way() {
        let of = |s: &str| args(s.split_whitespace().map(String::from));
        for s in ["--project=my-project", "--project my-project", "-p my-project", "-p=my-project"] {
            assert_eq!(of(s).unwrap().unwrap().project.as_deref(), Some("my-project"), "{s}");
        }
        let a = of("--project=my-project data.csv").unwrap().unwrap();
        assert!(a.project.is_some() && a.file.is_some());
        for s in ["--project=", "--project", "-p --config", "--projects=x"] {
            assert!(of(s).is_err(), "{s}");
        }
    }
}
