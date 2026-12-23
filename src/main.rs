use prammm::{
    capture, config, logging, mcp, organize, paths, pipeline, platform, recorder, service,
    sessions, transcribe,
};

use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::AtomicBool;
use std::time::{Duration, Instant};

use anyhow::{Context, Result};
use chrono::{DateTime, Local};
use clap::{Parser, Subcommand, ValueEnum};
use sysinfo::{Pid, ProcessesToUpdate, System};

use capture::Source;
use sessions::{Call, ProcessTable};
use transcribe::{Engine, Speaker};

#[derive(Parser)]
#[command(version, about = "Records calls and transcribes them locally")]
struct Cli {
    #[command(subcommand)]
    command: Command,
}

#[derive(Subcommand)]
enum Command {
    /// Record the mic (left) and the call audio (right) into a 16 kHz WAV.
    Record(RecordArgs),
    /// Transcribe a 16 kHz WAV. Stereo: left = Me, right = Others. Mono: Me.
    Transcribe {
        wav: PathBuf,
        #[arg(long, default_value_t = 4)]
        threads: i32,
        /// Also write the transcript to this markdown file.
        #[arg(long)]
        out: Option<PathBuf>,
    },
    /// Checks for the parts the recorder depends on.
    Doctor {
        #[command(subcommand)]
        check: DoctorCheck,
    },
    /// Run the auto-recorder in this console, without the tray (Ctrl+C to stop).
    Run,
    /// Transcribe one recorded call folder (the tray runs this after each call).
    Process {
        dir: PathBuf,
        #[arg(long, default_value_t = 4)]
        threads: i32,
    },
    /// List recorded calls and their status.
    Calls,
    /// File a call again, after changing the config: a call id, call folder or transcript file.
    Refile { call: String },
    /// Summarise a call again with the local model, then file it again.
    Summarize { call: String },
    /// Show the settings file (where transcripts go); --edit opens it in a text editor.
    Config {
        #[arg(long)]
        edit: bool,
    },
    /// MCP server on stdin/stdout, so Claude can list, search and read your meetings (read-only).
    Mcp,
    /// Register `prammm mcp` in Claude Code (all projects) and the Claude desktop app.
    ConnectClaude {
        /// Remove the registration instead.
        #[arg(long)]
        remove: bool,
        /// The prammm program Claude should start (default: this one).
        #[arg(long)]
        exe: Option<PathBuf>,
    },
}

#[derive(clap::Args)]
struct RecordArgs {
    #[arg(long, default_value_t = 60)]
    seconds: u64,
    /// Left channel: the capture device whose name contains this text (default: communications mic).
    #[arg(long)]
    mic: Option<String>,
    /// Right channel source.
    #[arg(long, value_enum, default_value = "system")]
    others: OthersSource,
    /// Right channel: this process's audio (overrides --others).
    #[arg(long)]
    others_pid: Option<u32>,
    /// With --others-pid: only that process, not its children.
    #[arg(long)]
    no_tree: bool,
    /// Right channel: loopback of the output device whose name contains this text (overrides --others).
    #[arg(long)]
    others_device: Option<String>,
    #[arg(long)]
    out: Option<PathBuf>,
}

#[derive(Subcommand)]
enum DoctorCheck {
    /// Print active audio sessions every few seconds (Ctrl+C to stop).
    Watch {
        #[arg(long, default_value_t = 2)]
        interval: u64,
        #[arg(long)]
        count: Option<u64>,
    },
    /// List today's meetings from the open Outlook app, as Prammm sees them.
    Calendar,
    /// Show the default input and output devices.
    Devices,
    /// Titles of Teams' visible windows right now (the meeting window names the meeting).
    Windows,
    /// Start the summary model and ask it one short question, to check it works and how fast.
    Summary,
    /// Look for a newer version, download it and check its signature, without installing it.
    Update,
    /// Count meetings per organizer tenant, to set `internal_tenant_ids` in the config.
    Tenants {
        #[arg(long, default_value_t = 60)]
        days: i64,
    },
}

#[derive(Clone, Copy, ValueEnum)]
enum OthersSource {
    /// Everything played on the default output device.
    System,
    /// The output device of the running call in Teams, Zoom, Webex, Slack or a browser (and
    /// its mic for the left channel).
    #[value(alias = "teams")]
    Call,
}

fn main() -> Result<()> {
    match Cli::parse().command {
        Command::Record(args) => record(args),
        Command::Transcribe { wav, threads, out } => transcribe_file(&wav, threads, out),
        Command::Doctor { check } => match check {
            DoctorCheck::Watch { interval, count } => doctor_watch(interval, count),
            DoctorCheck::Calendar => doctor_calendar(),
            DoctorCheck::Devices => doctor_devices(),
            DoctorCheck::Windows => doctor_windows(),
            DoctorCheck::Summary => doctor_summary(),
            DoctorCheck::Update => doctor_update(),
            DoctorCheck::Tenants { days } => doctor_tenants(days),
        },
        Command::Run => run_console(),
        Command::Process { dir, threads } => {
            logging::init()?;
            let result = pipeline::process_call(&dir, threads);
            if let Err(e) = &result {
                log::error!("process {}: {e:#}", dir.display());
            }
            result
        }
        Command::Calls => list_calls(),
        Command::Refile { call } => {
            logging::init()?;
            let dir = call_dir(&call)?;
            let result = pipeline::file(&dir);
            match &result {
                Ok(()) => {
                    let meta = recorder::CallMeta::load(&dir)?;
                    if let Some(filing) = meta.filing {
                        println!("filed to {}", filing.path.display());
                    }
                }
                Err(e) => log::error!("refile {}: {e:#}", meta_id(&dir)),
            }
            result
        }
        Command::Summarize { call } => {
            logging::init()?;
            let dir = call_dir(&call)?;
            let result = pipeline::summarize_call(&dir);
            match &result {
                Ok(()) => {
                    let meta = recorder::CallMeta::load(&dir)?;
                    if let Some(summary) = meta.summary {
                        println!("{}\n\n{}", summary.title, summary.summary);
                        for action in summary.actions {
                            println!("- {action}");
                        }
                    }
                }
                Err(e) => log::error!("summarize {}: {e:#}", meta_id(&dir)),
            }
            result
        }
        Command::Mcp => {
            let library = mcp::Library::new(paths::audio_dir());
            mcp::serve(&library, std::io::stdin().lock(), std::io::stdout().lock())
        }
        Command::ConnectClaude { remove, exe } => connect_claude(remove, exe),
        Command::Config { edit } => {
            let path = config::config_path();
            config::Config::load_or_create()?;
            println!("{}", path.display());
            if edit {
                platform::edit_text(&path)?;
            }
            Ok(())
        }
    }
}

fn connect_claude(remove: bool, exe: Option<PathBuf>) -> Result<()> {
    let exe = match exe {
        Some(exe) => exe,
        None => std::env::current_exe()?,
    };
    let exe = std::path::absolute(&exe)?;
    anyhow::ensure!(remove || exe.is_file(), "{} does not exist", exe.display());
    let mut failed = false;

    // Claude Code: replace any earlier entry, so the path is always current. Prammm used to be
    // called Scribe; its old entry goes too (an error just means there was none).
    let _ = claude_cli(&["mcp", "remove", "--scope", "user", "scribe"]);
    let had = claude_cli(&["mcp", "remove", "--scope", "user", "prammm"]);
    let code = if remove {
        match had {
            Ok(_) => Ok("removed \"prammm\"".to_string()),
            Err(e) if e.to_string().contains("not found") => Ok("\"prammm\" was not registered".to_string()),
            Err(e) => Err(e),
        }
    } else {
        let exe_text = exe.to_string_lossy();
        claude_cli(&["mcp", "add", "--scope", "user", "prammm", "--", &exe_text, "mcp"])
            .map(|_| "added \"prammm\" for all projects".to_string())
    };
    match code {
        Ok(done) => println!("Claude Code: {done}."),
        Err(e) => {
            failed = true;
            println!("Claude Code: not changed: {e:#}");
        }
    }

    // Claude desktop app.
    match mcp::desktop_config_path() {
        Some(path) if remove || path.parent().is_some_and(|p| p.is_dir()) => {
            match mcp::set_desktop_entry(&path, (!remove).then_some(exe.as_path())) {
                Ok(true) if remove => println!("Claude desktop app: removed \"prammm\". Restart the app."),
                Ok(true) => println!(
                    "Claude desktop app: added \"prammm\" to {}. Quit the app from its tray icon and start it again.",
                    path.display()
                ),
                Ok(false) => println!("Claude desktop app: already up to date."),
                Err(e) => {
                    failed = true;
                    println!("Claude desktop app: not changed: {e:#}");
                }
            }
        }
        _ => println!("Claude desktop app: not installed, skipped."),
    }
    anyhow::ensure!(!failed, "Claude registration did not fully succeed");
    Ok(())
}

/// Runs the `claude` command line; the error carries its output.
fn claude_cli(args: &[&str]) -> Result<String> {
    let run = |program: &str| std::process::Command::new(program).args(args).output();
    let output = match run("claude") {
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => run("claude.cmd"),
        other => other,
    }
    .context("the `claude` command was not found; is Claude Code installed?")?;
    let text = format!(
        "{}{}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
    anyhow::ensure!(output.status.success(), "{}", text.trim());
    Ok(text)
}

/// A call folder from a call id, a call folder, or a filed transcript (its `audio:` line).
fn call_dir(arg: &str) -> Result<PathBuf> {
    let path = PathBuf::from(arg);
    if path.is_dir() {
        return Ok(path);
    }
    if path.is_file() {
        let text = std::fs::read_to_string(&path)?;
        let audio = text
            .lines()
            .skip(1)
            .take_while(|l| *l != "---")
            .find_map(|l| l.strip_prefix("audio: "))
            .context("this file has no `audio:` line; is it a Prammm transcript?")?;
        let dir: String = serde_json::from_str(audio).unwrap_or_else(|_| audio.to_string());
        let dir = PathBuf::from(dir);
        // Transcripts filed before the rename point into Scribe's old audio folder.
        if !dir.is_dir()
            && let Some(id) = dir.file_name()
            && paths::audio_dir().join(id).is_dir()
        {
            return Ok(paths::audio_dir().join(id));
        }
        return Ok(dir);
    }
    let dir = paths::audio_dir().join(arg);
    anyhow::ensure!(dir.is_dir(), "no call {arg} (see `prammm calls`)");
    Ok(dir)
}

fn meta_id(dir: &std::path::Path) -> String {
    dir.file_name().unwrap_or_default().to_string_lossy().into_owned()
}

fn list_calls() -> Result<()> {
    let mut dirs: Vec<PathBuf> = std::fs::read_dir(paths::audio_dir())?
        .flatten()
        .map(|e| e.path())
        .collect();
    dirs.sort();
    for dir in dirs {
        let Ok(meta) = recorder::CallMeta::load(&dir) else {
            continue;
        };
        let minutes = meta
            .ended
            .map(|end| (end - meta.started).num_seconds() as f64 / 60.0)
            .unwrap_or(0.0);
        let (project, title) = meta
            .filing
            .map(|f| (f.project, f.title.unwrap_or_default()))
            .unwrap_or_default();
        println!(
            "{}  {:>5.1} min  {:<12} {:<14} {} {}{}",
            meta.id,
            minutes,
            format!("{:?}", meta.status),
            project,
            if meta.summary.is_some() { "S" } else { "-" },
            title,
            meta.error.map(|e| format!("  ({e})")).unwrap_or_default()
        );
    }
    Ok(())
}

fn run_console() -> Result<()> {
    logging::init()?;
    let (_command_tx, command_rx) = std::sync::mpsc::channel();
    let (status_tx, status_rx) = std::sync::mpsc::channel();
    std::thread::spawn(move || {
        for status in status_rx {
            println!("{}  status {status:?}", Local::now().format("%H:%M:%S"));
        }
    });
    println!("Watching for calls; log: {}", logging::log_path().display());
    service::run(
        command_rx,
        status_tx,
        Box::new(|message| println!("{}  NOTIFY {message}", Local::now().format("%H:%M:%S"))),
    )
}

fn record(args: RecordArgs) -> Result<()> {
    let seconds = args.seconds;
    let out = match args.out {
        Some(path) => path,
        None => {
            let dir = paths::audio_dir();
            std::fs::create_dir_all(&dir)?;
            dir.join(format!("{}.wav", Local::now().format("%Y%m%d-%H%M%S")))
        }
    };
    // Per-process loopback of Teams records silence (phase 0 finding), so "call" means the
    // devices the meeting app's own sessions are on: the mic it captures and the output it plays to.
    let call = if matches!(args.others, OthersSource::Call) {
        #[cfg(windows)]
        wasapi::initialize_mta().ok()?;
        let mut table = ProcessTable::new();
        table.refresh();
        let call = sessions::poll(&mut table, sessions::APP_SETTINGS.iter().map(|s| s.to_string()).collect::<Vec<_>>().as_slice())?;
        if !call.in_call() {
            anyhow::bail!("no call is running (no meeting app or browser holds a mic)");
        }
        Some(call)
    } else {
        None
    };
    let left = match (args.mic, &call) {
        (Some(part), _) => Source::MicNamed(part),
        (None, Some(Call { mic_device_id: Some(id), .. })) => Source::DeviceId(id.clone()),
        (None, _) => Source::Mic,
    };
    let right = if let Some(pid) = args.others_pid {
        Source::ProcessLoopback { pid, tree: !args.no_tree }
    } else if let Some(part) = args.others_device {
        Source::DeviceLoopback(part)
    } else {
        match &call {
            Some(Call { output_device_id: Some(id), .. }) => Source::DeviceId(id.clone()),
            // macOS records what every app plays; the app has no output device of its own.
            Some(_) if cfg!(target_os = "macos") => Source::SystemLoopback,
            Some(call) => anyhow::bail!("{} holds the mic but plays no audio yet", call.app_name()),
            None => Source::SystemLoopback,
        }
    };
    eprintln!("Recording {seconds} s: left = {left:?}, right = {right:?} -> {}", out.display());
    let stats = capture::record(
        [left, right],
        &out,
        Arc::new(AtomicBool::new(false)),
        Some(Duration::from_secs(seconds)),
    )?;
    eprintln!(
        "Done: {:.1} s; packets {:?}; padded {:?} / trimmed {:?} samples",
        stats.seconds, stats.packets, stats.padded_samples, stats.trimmed_samples
    );
    Ok(())
}

fn transcribe_file(wav: &std::path::Path, threads: i32, out: Option<PathBuf>) -> Result<()> {
    let load = Instant::now();
    let engine = Engine::new(&paths::models_dir(), threads)?;
    eprintln!("Model loaded in {:.1} s", load.elapsed().as_secs_f64());

    let channels = transcribe::read_wav(wav)?;
    let audio_seconds = channels[0].len() as f64 / capture::SAMPLE_RATE as f64;
    let work = Instant::now();
    let mut turns = Vec::new();
    for (ch, samples) in channels.iter().enumerate().take(2) {
        let speaker = if ch == 0 { Speaker::Me } else { Speaker::Others };
        turns.extend(engine.transcribe(samples, speaker)?);
    }
    let turns = transcribe::merge(turns);
    let elapsed = work.elapsed().as_secs_f64();

    let mut text = String::new();
    for turn in &turns {
        text.push_str(&format!(
            "**[{}] {}:** {}\n\n",
            transcribe::format_time(turn.start),
            turn.speaker.label(),
            turn.text
        ));
    }
    print!("{text}");
    if let Some(path) = out {
        std::fs::write(&path, &text)?;
    }

    let mut sys = System::new();
    sys.refresh_processes(ProcessesToUpdate::Some(&[Pid::from_u32(std::process::id())]), true);
    let memory_mb = sys
        .process(Pid::from_u32(std::process::id()))
        .map(|p| p.memory() / 1_048_576)
        .unwrap_or(0);
    eprintln!(
        "Audio {:.0} s, transcribed in {:.1} s (RTF {:.3}), {} turns, memory {} MB",
        audio_seconds,
        elapsed,
        elapsed / audio_seconds.max(0.001),
        turns.len(),
        memory_mb
    );
    Ok(())
}

#[cfg(target_os = "macos")]
fn doctor_watch(interval: u64, count: Option<u64>) -> Result<()> {
    let mut table = ProcessTable::new();
    let mut round = 0;
    let all: Vec<String> = sessions::APP_SETTINGS.iter().map(|s| s.to_string()).collect();
    loop {
        let call = sessions::poll(&mut table, &all)?;
        println!(
            "{}  call {}  mic {}",
            Local::now().format("%H:%M:%S"),
            if call.in_call() { call.app_name() } else { "-" },
            capture::device_name(call.mic_device_id.as_deref(), "-"),
        );
        for line in sessions::describe()? {
            println!("    {line}");
        }
        round += 1;
        if count.is_some_and(|c| round >= c) {
            return Ok(());
        }
        std::thread::sleep(Duration::from_secs(interval));
    }
}

#[cfg(windows)]
fn doctor_watch(interval: u64, count: Option<u64>) -> Result<()> {
    wasapi::initialize_mta().ok()?;
    let mut table = ProcessTable::new();
    let mut round = 0;
    let all: Vec<String> = sessions::APP_SETTINGS.iter().map(|s| s.to_string()).collect();
    loop {
        table.refresh();
        let active = sessions::active_sessions(&mut table)?;
        let call = sessions::Call::from_sessions(&active, &all);
        println!(
            "{}  teams root {:?}  call {}",
            Local::now().format("%H:%M:%S"),
            table.teams_root_pid(),
            if call.in_call() { call.app_name() } else { "-" }
        );
        for s in &active {
            let app = sessions::app_for_exe(&s.process).map(|a| a.name).unwrap_or(if s.teams_tree { "teams" } else { "" });
            println!(
                "    {:<7} {:<28} pid {:<6} {:<7} peak {:.3}  [{}]",
                format!("{:?}", s.direction),
                s.process,
                s.pid,
                app,
                s.peak,
                s.device
            );
        }
        round += 1;
        if count.is_some_and(|c| round >= c) {
            return Ok(());
        }
        std::thread::sleep(Duration::from_secs(interval));
    }
}

fn doctor_summary() -> Result<()> {
    let config = config::Config::load_or_create()?.summary;
    match config.engine {
        config::SummaryEngine::Local => {
            println!("engine:       local (llama.cpp)");
            println!("llama-server: {}", prammm::llm::server_exe()?.display());
            println!("model:        {}", prammm::llm::model_path(&config).display());
        }
        config::SummaryEngine::Server => {
            println!("engine:       server");
            println!("url:          {}", config.url);
            println!("model:        {}", config.model);
        }
    }
    let started = Instant::now();
    let llm = prammm::llm::Llm::start(&config)?;
    println!("ready in {:.1} s", started.elapsed().as_secs_f64());
    let asked = Instant::now();
    let answer = llm.chat(
        "Answer in JSON.",
        "Give a three-word title for a meeting about next year's budget.",
        serde_json::json!({
            "type": "object",
            "properties": { "title": { "type": "string" } },
            "required": ["title"]
        }),
    )?;
    println!(
        "answer in {:.1} s: {}",
        asked.elapsed().as_secs_f64(),
        answer["title"].as_str().unwrap_or_default()
    );
    Ok(())
}

fn doctor_update() -> Result<()> {
    println!("version:  {}", prammm::update::Version::current());
    match prammm::update::can_update() {
        Ok(()) => println!("updates:  this copy can update itself"),
        Err(e) => println!("updates:  this copy does not update itself: {e:#}"),
    }
    match prammm::update::look("doctor")? {
        Some(ready) => println!("newest:   {}, downloaded and checked", ready.version),
        None => println!("newest:   nothing newer to install"),
    }
    Ok(())
}

fn doctor_windows() -> Result<()> {
    let mut table = ProcessTable::new();
    table.refresh();
    let pids = table.teams_pids();
    println!("{} pids: {pids:?}", sessions::TEAMS_EXE);
    for title in prammm::windows_titles::window_titles(&pids) {
        println!("  {title}");
    }
    Ok(())
}

fn doctor_calendar() -> Result<()> {
    let today = Local::now().date_naive();
    let start = today.and_hms_opt(0, 0, 0).unwrap().and_local_timezone(Local).unwrap();
    let end = start + chrono::Duration::days(1);
    let meetings = prammm::outlook::list_meetings(&start.to_rfc3339(), &end.to_rfc3339())?;
    println!("{} meetings today in Outlook", meetings.len());
    for m in meetings {
        let local = |s: &str| {
            DateTime::parse_from_rfc3339(s)
                .map(|t| t.with_timezone(&Local).format("%H:%M").to_string())
                .unwrap_or_else(|_| s.to_string())
        };
        println!(
            "  {}-{}  {}{}{}",
            local(&m.start),
            local(&m.end),
            m.title.trim(),
            if m.join_url.is_some() { "" } else { "  (no Teams link)" },
            match m.organizer_internal {
                Some(true) => "  [internal]",
                Some(false) => "  [external]",
                None => "",
            }
        );
    }
    Ok(())
}

#[cfg(target_os = "macos")]
fn doctor_devices() -> Result<()> {
    use prammm::coreaudio as ca;
    let input = ca::default_input().ok();
    let output = ca::default_output().ok();
    for device in ca::devices()? {
        let mark = match (Some(device) == input, Some(device) == output) {
            (true, true) => "default in+out",
            (true, false) => "default in",
            (false, true) => "default out",
            _ => "",
        };
        println!(
            "{:<15} {:<4} {}  [{}]",
            mark,
            if ca::has_input(device) { "mic" } else { "" },
            ca::name(device).unwrap_or_default(),
            ca::uid(device).unwrap_or_default()
        );
    }
    Ok(())
}

#[cfg(windows)]
fn doctor_devices() -> Result<()> {
    use wasapi::{DeviceEnumerator, Direction, Role};
    wasapi::initialize_mta().ok()?;
    let enumerator = DeviceEnumerator::new()?;
    for direction in [Direction::Capture, Direction::Render] {
        for role in [Role::Console, Role::Communications] {
            let name = enumerator
                .get_default_device_for_role(direction, role)
                .and_then(|d| d.get_friendlyname())
                .unwrap_or_else(|e| format!("(none: {e})"));
            println!("{:<8} {:<15} {}", format!("{direction:?}"), format!("{role:?}"), name);
        }
    }
    Ok(())
}

/// Which Microsoft 365 tenants organised your meetings in the last `days` days, to fill in
/// `internal_tenant_ids`. Your own company is usually the one with the most organizers.
fn doctor_tenants(days: i64) -> Result<()> {
    let end = Local::now();
    let mut tenants: std::collections::BTreeMap<String, (usize, std::collections::HashSet<String>)> =
        Default::default();
    // Outlook is asked a month at a time.
    let mut from = end - chrono::Duration::days(days);
    while from < end {
        let to = (from + chrono::Duration::days(30)).min(end);
        for meeting in prammm::outlook::list_meetings(&from.to_rfc3339(), &to.to_rfc3339())? {
            let tenant = meeting
                .join_url
                .as_deref()
                .and_then(organize::tenant_id)
                .unwrap_or_else(|| "(no Teams link)".into());
            let entry = tenants.entry(tenant).or_default();
            entry.0 += 1;
            entry.1.insert(meeting.organizer.unwrap_or_default());
        }
        from = to;
    }
    let mut rows: Vec<_> = tenants.into_iter().collect();
    rows.sort_by(|a, b| b.1.1.len().cmp(&a.1.1.len()).then(b.1.0.cmp(&a.1.0)));
    println!("tenant                                 meetings  organizers");
    for (tenant, (count, organizers)) in rows {
        println!("{tenant:<38} {count:>8}  {:>10}", organizers.len());
    }
    Ok(())
}

