//! rwed — on-demand local voice dictation for Sway/Wayland.
//!
//! One binary, no daemon: `rwed` toggles a forked session process that
//! records, transcribes locally (whisper.cpp) and pastes the text.

mod audio;
mod bench;
mod clipboard;
mod config;
mod doctor;
mod focus;
mod inject;
mod llm;
mod model;
mod notify;
mod paths;
mod session;
mod stt;
mod test_cmd;
mod toggle;
mod vad;

use clap::{Parser, Subcommand};

#[derive(Parser)]
#[command(
    name = "rwed",
    version,
    about = "on-demand local voice dictation for Sway/Wayland (whisper.cpp, Vulkan)"
)]
struct Cli {
    /// Verbose logging on stderr (session + child).
    #[arg(short, long, global = true)]
    verbose: bool,
    /// Override the configured model (config `model`) for this run.
    #[arg(long, global = true)]
    model: Option<String>,
    /// Override the configured device, vulkan | cpu (config `device`).
    #[arg(long, global = true)]
    device: Option<String>,
    /// Skip the LLM refine pass for this run (config `llm.enabled`).
    #[arg(long, global = true)]
    no_llm: bool,

    #[command(subcommand)]
    command: Option<Command>,
}

#[derive(Subcommand)]
enum Command {
    /// Toggle: start recording, or commit the running session (default).
    Start {
        /// Never toggle — error if a session is already running.
        #[arg(short, long)]
        exclusive: bool,
    },
    /// Explicit commit of the running session (toggle while recording).
    /// While idle: a no-op with a warning.
    Stop,
    /// Show whether a session is running.
    Status,
    /// Cancel the running session (drop the recording).
    Cancel,
    /// Verify the environment (M0 gate).
    Doctor {
        /// Print only the result line (for scripts).
        #[arg(short, long)]
        quiet: bool,
    },
    /// Benchmark model load + RTF per device (M0 spike).
    Bench,
    /// Test the pipeline without the microphone.
    Test {
        /// Audio file to transcribe (any format ffmpeg reads).
        /// Omitted = 5 s of silence (hallucination-guard check).
        input: Option<String>,
        /// Print the raw transcript, skip the hallucination filter.
        #[arg(long)]
        raw: bool,
    },
    /// Manage models (list, download, verify, remove).
    Model {
        #[command(subcommand)]
        action: ModelAction,
    },
}

#[derive(Subcommand)]
enum ModelAction {
    List,
    Download {
        /// Model name or language alias: "it" → small (multilingual),
        /// "it-turbo" → turbo, "en" → small.en (default).
        name: Option<String>,
    },
    Verify {
        /// Model name or language alias (default: small.en).
        name: Option<String>,
    },
    Remove {
        /// Model name or language alias (default: small.en). Refuses the active default.
        name: Option<String>,
    },
}

fn main() {
    let cli = Cli::parse();
    let code = match run(cli) {
        Ok(()) => 0,
        Err(e) => {
            eprintln!("rwed: {e:#}");
            1
        }
    };
    std::process::exit(code);
}

fn run(cli: Cli) -> anyhow::Result<()> {
    // Set up before the fork so the session child inherits the log sink.
    // (install_log_capture is a Once; safe to call unconditionally.)
    if cli.verbose {
        crate::stt::install_log_capture();
        crate::stt::set_verbose(true);
    } else {
        // Even non-verbose sessions capture their last log lines (for
        // diagnostics); nothing is printed without --verbose.
        crate::stt::install_log_capture();
    }

    // CLI overrides (SPEC §7: --model/--device on all subcommands) are
    // propagated to the forked session child through the environment,
    // which fork() inherits.
    if let Some(m) = &cli.model {
        std::env::set_var("RWED_MODEL", m);
    }
    if let Some(d) = &cli.device {
        match d.as_str() {
            "vulkan" | "cpu" => std::env::set_var("RWED_DEVICE", d),
            _ => anyhow::bail!("--device takes vulkan|cpu, got {d:?}"),
        }
    }
    if cli.no_llm {
        std::env::set_var("RWED_NO_LLM", "1");
    }

    match cli.command {
        None | Some(Command::Start { exclusive: false }) => {
            // The child never gets here: it runs the session inside
            // toggle() (which never returns) so its flock is never dropped.
            match crate::toggle::toggle()? {
                crate::toggle::ToggleOutcome::Signalled(pid) => {
                    println!("commit requested (session pid {pid})");
                    Ok(())
                }
                crate::toggle::ToggleOutcome::Spawned(pid) => {
                    println!("recording started (pid {pid})");
                    Ok(())
                }
            }
        }
        Some(Command::Start { exclusive: true }) => match crate::toggle::start()? {
            crate::toggle::ToggleOutcome::Spawned(pid) => {
                println!("recording started (pid {pid})");
                Ok(())
            }
            crate::toggle::ToggleOutcome::Signalled(pid) => {
                anyhow::bail!("a session is already running (pid {pid})")
            }
        },
        Some(Command::Stop) => {
            match crate::toggle::stop() {
                Ok(Some(pid)) => println!("commit requested (session pid {pid})"),
                Ok(None) => eprintln!("rwed: no session to stop (nothing is recording)"),
                Err(e) => return Err(e),
            }
            Ok(())
        }
        Some(Command::Status) => {
            print_status()?;
            Ok(())
        }
        Some(Command::Cancel) => {
            match crate::toggle::cancel()? {
                pid => println!("cancel requested (session pid {pid})"),
            }
            Ok(())
        }
        Some(Command::Doctor { quiet }) => {
            let report = crate::doctor::run_doctor(quiet);
            if quiet {
                println!(
                    "{}",
                    if report.all_ok {
                        "ok"
                    } else {
                        "problems found"
                    }
                );
            }
            std::process::exit(if report.all_ok { 0 } else { 2 });
        }
        Some(Command::Bench) => crate::bench::run_bench(),
        Some(Command::Test { input, raw }) => crate::test_cmd::run_test(input.as_deref(), raw),
        Some(Command::Model { action }) => match action {
            ModelAction::List => {
                let models = crate::model::list_models();
                if models.is_empty() {
                    println!(
                        "no models installed — run: rwed model download small.en (English) \
                         or rwed model download it (Italian)"
                    );
                }
                for (name, size) in models {
                    println!("{name:16} {:>6.1} MiB", size / (1024 * 1024));
                }
                Ok(())
            }
            ModelAction::Download { name } => {
                let name = name.unwrap_or_else(|| "small.en".into());
                let r = crate::model::resolve_name(&name);
                let msg = crate::model::download(&r.model)?;
                println!("{msg}");
                if let Some(lang) = &r.language {
                    if !r.model.contains(".en") {
                        println!(
                            "to use it: set model = \"{}\" and language = \"{}\" in ~/.config/rwed/rwed.toml",
                            r.model, lang
                        );
                    }
                }
                Ok(())
            }
            ModelAction::Verify { name } => {
                let name = name.unwrap_or_else(|| "small.en".into());
                let r = crate::model::resolve_name(&name);
                let (sha, ok) = crate::model::verify(&r.model)?;
                println!(
                    "{}: {sha} ({})",
                    r.model,
                    if ok {
                        "verified"
                    } else {
                        "NOT in cache — treat as suspect"
                    }
                );
                Ok(())
            }
            ModelAction::Remove { name } => {
                let name = name.unwrap_or_else(|| "small.en".into());
                let r = crate::model::resolve_name(&name);
                crate::model::remove(&r.model)?;
                println!("{} removed", r.model);
                Ok(())
            }
        },
    }
}

fn print_status() -> anyhow::Result<()> {
    let pid = crate::toggle::read_session_pid();
    let probe = crate::toggle::lock_probe();
    match (pid, probe) {
        (Some(pid), crate::toggle::LockProbe::Busy) => {
            // SPEC §7: recording: pid=… model=… elapsed=…s device=…
            let mut parts = vec![format!("pid={pid}")];
            let now = std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .ok()
                .map(|d| d.as_secs());
            if let Ok(content) = std::fs::read_to_string(crate::paths::active_file()) {
                match serde_json::from_str::<serde_json::Value>(&content) {
                    Ok(v) => {
                        let model = v.get("model").and_then(|m| m.as_str()).unwrap_or("?");
                        let device = v.get("device").and_then(|d| d.as_str()).unwrap_or("?");
                        parts.push(format!("model={model}"));
                        if let (Some(started), Some(n)) =
                            (v.get("started").and_then(|s| s.as_u64()), now)
                        {
                            parts.push(format!("elapsed={}s", n.saturating_sub(started)));
                        }
                        parts.push(format!("device={device}"));
                    }
                    Err(_) => {
                        // Pre-v0.2 state file (bare pid) — still readable.
                        parts.push(format!("info={content}"));
                    }
                }
            }
            println!("recording: {}", parts.join(" "));
            println!("commit: rwed   |   cancel: rwed cancel");
        }
        (Some(pid), crate::toggle::LockProbe::Free) => {
            // The kernel released the lock (process gone); the file just
            // keeps the last pid. This *is* idle — the note is for humans.
            println!("idle (stale pid {pid} in lockfile — harmless)");
        }
        (Some(pid), crate::toggle::LockProbe::Error(e)) => {
            println!("lockfile error: {e} (pid {pid} on file)");
        }
        (None, _) => println!("idle — no session running"),
    }
    Ok(())
}
