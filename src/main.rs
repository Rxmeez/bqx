//! bqx: a BigQuery terminal client.
mod ai;
mod app;
mod bq;
mod catalog;
mod config;
mod editor;
mod export;
mod grid;
mod sql;
mod store;
mod ui;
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

  -p, --project <id>   start in this project
      --config         write a default config file and print its path
  -h, --help           show this help
  -V, --version        show the version

Credentials come from: gcloud auth application-default login
Press F1 inside the app for keyboard shortcuts.";

struct Args {
    project: Option<String>,
    file: Option<std::path::PathBuf>,
}

fn args() -> Result<Option<Args>> {
    let mut a = Args { project: None, file: None };
    let mut it = std::env::args().skip(1);
    while let Some(s) = it.next() {
        match s.as_str() {
            "-h" | "--help" => {
                println!("{USAGE}");
                return Ok(None);
            }
            "-V" | "--version" => {
                println!("bqx {}", env!("CARGO_PKG_VERSION"));
                return Ok(None);
            }
            "--config" => {
                println!("{}", config::Config::write_default()?.display());
                return Ok(None);
            }
            "-p" | "--project" => a.project = Some(it.next().ok_or_else(|| anyhow::anyhow!("--project needs a value"))?),
            s if s.starts_with('-') => anyhow::bail!("Unknown option {s}\n\n{USAGE}"),
            s => a.file = Some(s.into()),
        }
    }
    Ok(Some(a))
}

fn main() -> Result<()> {
    let Some(args) = args()? else { return Ok(()) };
    let cfg = config::Config::load()?;
    let mouse = cfg.mouse;
    let store = store::Store::open(&config::data_dir())?;
    let rt = tokio::runtime::Builder::new_multi_thread().worker_threads(4).enable_all().build()?;
    let (tx, rx) = mpsc::channel();
    let mut app = App::new(cfg, store, rt.handle().clone(), tx.clone())?;
    if let Some(p) = &args.project {
        app.set_project(p);
        app.toast = None;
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
    enter(mouse)?;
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
    execute!(stdout(), event::EnableBracketedPaste, terminal::SetTitle("bqx"))?;
    if mouse {
        execute!(stdout(), event::EnableMouseCapture)?;
    }
    // Tells Ctrl+Enter apart from Enter where the terminal supports it. Others
    // ignore the sequence; asking first can stall startup for two seconds.
    execute!(stdout(), event::PushKeyboardEnhancementFlags(event::KeyboardEnhancementFlags::DISAMBIGUATE_ESCAPE_CODES))?;
    Ok(())
}

fn leave() {
    let _ = execute!(stdout(), event::PopKeyboardEnhancementFlags, event::DisableMouseCapture, event::DisableBracketedPaste);
}

fn run(term: &mut ratatui::DefaultTerminal, app: &mut App, rx: mpsc::Receiver<Msg>, tx: mpsc::Sender<Msg>) -> Result<()> {
    draw(term, app)?;
    app.boot();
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
        if app.redraw {
            draw(term, app)?;
            app.redraw = false;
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
