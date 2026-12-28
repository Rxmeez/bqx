//! bqx: a BigQuery terminal client.
mod ai;
mod app;
mod bq;
mod catalog;
mod cli;
mod config;
mod dashboard;
mod editor;
mod export;
mod grid;
mod notify;
mod queries;
mod sql;
mod store;
mod ui;
mod update;
mod util;
mod values;

use anyhow::Result;
use app::{App, Msg};
use ratatui::crossterm::{event, execute, terminal};
use std::io::{IsTerminal, Read, Write, stdout};
use std::sync::mpsc;
use std::time::Instant;

#[global_allocator]
static ALLOC: mimalloc::MiMalloc = mimalloc::MiMalloc;

const USAGE: &str = "bqx: a BigQuery terminal client

Usage: bqx [options] [file.csv|file.tsv|file.parquet|file.sql]
       bqx -e \"SELECT ...\" [--format=csv|tsv|jsonl|parquet] [-o path]
       echo \"SELECT 1\" | bqx [--format=jsonl]
       bqx update [--check|--source]  download latest binary (or check / build main)

  -p, --project=<id>       Google Cloud billing project
  -e, --exec=<sql>         run SQL headlessly (use '-' to read stdin)
      --format=<fmt>       headless output: csv (default), tsv, jsonl, parquet
  -o, --output=<path>      write headless output to a file
      --dry-run            print estimated bytes/cost and exit without running
  -y, --yes                allow headless runs above confirm_above_usd
      --max-gb=<n>         override maximumBytesBilled (GB) for this run
      --location=<loc>     override job location (e.g. US, EU)
      --param=<k[:T]=v>    named query parameter (repeatable)
      --storage-api        use BigQuery Storage Read API Arrow stream
      --config             write a default config file and print its path
  -h, --help               show this help
  -V, --version            show the version and the commit it was built from

Credentials come from: gcloud auth application-default login
Press F1 inside the app for keyboard shortcuts.";

struct Args {
    project: Option<String>,
    file: Option<std::path::PathBuf>,
    exec: Option<String>,
    format: Option<cli::OutFormat>,
    output: Option<std::path::PathBuf>,
    dry_run: bool,
    yes: bool,
    max_gb: Option<f64>,
    location: Option<String>,
    params: Vec<bq::types::Param>,
    storage_api: bool,
}

fn args(mut it: impl Iterator<Item = String>) -> Result<Option<Args>> {
    let mut a = Args {
        project: None,
        file: None,
        exec: None,
        format: None,
        output: None,
        dry_run: false,
        yes: false,
        max_gb: None,
        location: None,
        params: vec![],
        storage_api: false,
    };
    let val = |flag: &str, v: Option<&str>| {
        v.map(str::trim)
            .filter(|v| !v.is_empty() && !v.starts_with('-'))
            .map(String::from)
            .ok_or_else(|| anyhow::anyhow!("{flag} needs a value"))
    };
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
                let flags: Vec<String> = it.collect();
                let source = flags.iter().any(|x| x == "--source");
                let check = flags.iter().any(|x| x == "--check");
                update::run(source, check)?;
                return Ok(None);
            }
            "--config" => {
                println!("{}", config::Config::write_default()?.display());
                return Ok(None);
            }
            "-p" | "--project" => a.project = Some(val("--project", it.next().as_deref())?),
            s if s.starts_with("--project=") || s.starts_with("-p=") => a.project = Some(val("--project", s.split_once('=').map(|x| x.1))?),
            "-e" | "--exec" => a.exec = Some(it.next().ok_or_else(|| anyhow::anyhow!("--exec needs SQL (or '-' for stdin)"))?),
            s if s.starts_with("--exec=") || s.starts_with("-e=") => a.exec = Some(s.split_once('=').map(|x| x.1.to_string()).unwrap_or_default()),
            "--format" => a.format = Some(cli::OutFormat::parse(&val("--format", it.next().as_deref())?)?),
            s if s.starts_with("--format=") => a.format = Some(cli::OutFormat::parse(s.split_once('=').map_or("", |x| x.1))?),
            "-o" | "--output" => a.output = Some(val("--output", it.next().as_deref())?.into()),
            s if s.starts_with("--output=") || s.starts_with("-o=") => a.output = Some(val("--output", s.split_once('=').map(|x| x.1))?.into()),
            "--dry-run" => a.dry_run = true,
            "-y" | "--yes" => a.yes = true,
            "--storage-api" => a.storage_api = true,
            "--max-gb" => a.max_gb = Some(val("--max-gb", it.next().as_deref())?.parse::<f64>().map_err(|_| anyhow::anyhow!("--max-gb needs a number"))?),
            s if s.starts_with("--max-gb=") => a.max_gb = Some(s.split_once('=').map_or("", |x| x.1).parse::<f64>().map_err(|_| anyhow::anyhow!("--max-gb needs a number"))?),
            "--location" => a.location = Some(val("--location", it.next().as_deref())?),
            s if s.starts_with("--location=") => a.location = Some(val("--location", s.split_once('=').map(|x| x.1))?),
            "--param" => a.params.push(cli::parse_param(&val("--param", it.next().as_deref())?)?),
            s if s.starts_with("--param=") => a.params.push(cli::parse_param(s.split_once('=').map_or("", |x| x.1))?),
            s if s.starts_with('-') => anyhow::bail!("Unknown option {s}\n\n{USAGE}"),
            s => a.file = Some(s.into()),
        }
    }
    Ok(Some(a))
}

fn main() -> Result<()> {
    let Some(args) = args(std::env::args().skip(1))? else { return Ok(()) };
    let cfg = config::Config::load()?;

    // Headless CLI / pipe mode: `-e`, `--dry-run`, `--format`, `--output`, or piped stdin.
    let piped = !std::io::stdin().is_terminal() && args.file.is_none();
    let headless = args.exec.is_some() || args.dry_run || args.format.is_some() || args.output.is_some() || piped;
    if headless {
        let sql = match args.exec.as_deref() {
            Some("-") | None => {
                if let Some(f) = &args.file {
                    std::fs::read_to_string(f)?
                } else {
                    let mut buf = String::new();
                    std::io::stdin().read_to_string(&mut buf)?;
                    buf
                }
            }
            Some(s) => s.to_string(),
        };
        anyhow::ensure!(!sql.trim().is_empty(), "No SQL provided. Pass -e \"SELECT ...\" or pipe SQL on stdin");
        let format = args
            .format
            .or_else(|| args.output.as_deref().and_then(cli::OutFormat::from_path))
            .unwrap_or(cli::OutFormat::Csv);
        return cli::run(
            &cfg,
            cli::ExecOpts {
                sql,
                project: args.project,
                location: args.location,
                format,
                output: args.output,
                dry_run: args.dry_run,
                yes: args.yes,
                max_gb: args.max_gb,
                params: args.params,
                storage_api: args.storage_api,
            },
        );
    }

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
            if let Some(q) = app.q() {
                q.file_path = Some(f.clone());
                q.named = true;
            }
        } else {
            app.open_file(f)?;
        }
    } else {
        app.maybe_start_tutorial();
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

/// Says so when the config file changed. Looking every 1.5s is cheap, needs
/// no system service, and works however an editor replaces the file.
fn watch(path: std::path::PathBuf, tx: mpsc::Sender<Msg>) {
    let look = |p: &std::path::Path| std::fs::metadata(p).ok().map(|m| (m.modified().ok(), m.len()));
    let mut seen = look(&path);
    let nap = |ms| std::thread::sleep(std::time::Duration::from_millis(ms));
    std::thread::spawn(move || {
        loop {
            nap(1500);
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
    let paused = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
    let paused_r = paused.clone();
    std::thread::spawn(move || {
        loop {
            if paused_r.load(std::sync::atomic::Ordering::Relaxed) {
                std::thread::sleep(std::time::Duration::from_millis(30));
                continue;
            }
            if !event::poll(std::time::Duration::from_millis(200)).unwrap_or(false) {
                continue;
            }
            if paused_r.load(std::sync::atomic::Ordering::Relaxed) {
                continue;
            }
            match event::read() {
                Ok(e) => {
                    if tx.send(app::keys::wrap(e)).is_err() {
                        break;
                    }
                }
                Err(_) => break,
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
        if std::mem::take(&mut app.edit_external) {
            paused.store(true, std::sync::atomic::Ordering::SeqCst);
            std::thread::sleep(std::time::Duration::from_millis(210));
            let err = open_external_editor(term, app);
            paused.store(false, std::sync::atomic::Ordering::SeqCst);
            // Drain any stray events that arrived right around suspension.
            while rx.try_recv().is_ok() {}
            if let Err(e) = err {
                app.toast(app::state::Tone::Bad, format!("$EDITOR failed: {e}"));
            }
            app.redraw = true;
        }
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

/// Suspends the TUI, opens the current query in `$VISUAL` / `$EDITOR` / `vi`,
/// reads any edits back into the editor buffer, and restores the terminal.
fn open_external_editor(term: &mut ratatui::DefaultTerminal, app: &mut App) -> Result<()> {
    let (sql, linked) = match app.q() {
        Some(q) => (q.ed.text().to_string(), q.file_path.clone()),
        None => return Ok(()),
    };
    let (path, temp) = match linked {
        Some(p) => {
            std::fs::write(&p, &sql)?;
            (p, false)
        }
        None => {
            let p = std::env::temp_dir().join(format!("bqx-edit-{}.sql", std::process::id()));
            std::fs::write(&p, &sql)?;
            (p, true)
        }
    };
    leave();
    ratatui::restore();
    let editor_cmd = std::env::var("VISUAL").or_else(|_| std::env::var("EDITOR")).unwrap_or_else(|_| "vi".into());
    let parts: Vec<&str> = editor_cmd.split_whitespace().collect();
    let (prog, extra) = parts.split_first().map_or(("vi", &[][..]), |(p, r)| (*p, r));
    let status = std::process::Command::new(prog).args(extra).arg(&path).status();
    *term = ratatui::init();
    enter(app.cfg.mouse)?;
    let res = match status {
        Ok(s) if s.success() => {
            let updated = std::fs::read_to_string(&path)?;
            if updated != sql
                && let Some(q) = app.q()
            {
                let len = q.ed.text().len();
                q.ed.replace(0..len, &updated);
                q.popup = None;
                q.ghost = None;
            }
            Ok(())
        }
        Ok(s) => Err(anyhow::anyhow!("{prog} exited with {s}")),
        Err(e) => Err(anyhow::anyhow!("Cannot start {prog}: {e}")),
    };
    if temp {
        let _ = std::fs::remove_file(&path);
    }
    res
}

fn draw(term: &mut ratatui::DefaultTerminal, app: &mut App) -> Result<()> {
    let mut out = stdout().lock();
    execute!(out, terminal::BeginSynchronizedUpdate)?;
    drop(out);
    term.draw(|f| ui::draw(f, app))?;
    let mut out = stdout().lock();
    execute!(out, terminal::EndSynchronizedUpdate)?;
    out.flush()?;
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
        let h = of("-e select_1 --format=jsonl --dry-run --yes --max-gb=5 --param=a=1 --storage-api").unwrap().unwrap();
        assert_eq!(h.exec.as_deref(), Some("select_1"));
        assert_eq!(h.format, Some(crate::cli::OutFormat::Jsonl));
        assert!(h.dry_run && h.yes && h.storage_api);
        assert_eq!(h.max_gb, Some(5.0));
        assert_eq!(h.params.len(), 1);
    }
}
