#![cfg_attr(windows, windows_subsystem = "windows")]

use clap::{Parser, Subcommand};
use vapor_gui_core::GuiMode;

#[derive(Debug, Parser)]
#[command(name = "vapor-setup", about = "Install standalone Vapor")]
struct Args {
    #[command(subcommand)]
    command: Option<Command>,
}

#[derive(Debug, Subcommand)]
enum Command {
    /// Install and activate the latest signed Vapor release for this platform.
    Install {
        #[arg(long, default_value = "stable")]
        channel: String,
        /// Print only the canonical installed release root for automation.
        #[arg(long)]
        print_root: bool,
    },
    /// Repair the active stable Vapor release.
    Repair {
        #[arg(long, hide = true)]
        handoff_worker: bool,
    },
    /// Remove Vapor program files while preserving Vapor User Data.
    Uninstall {
        #[arg(long)]
        confirm: bool,
        #[arg(long, hide = true)]
        handoff_worker: bool,
    },
}

fn main() -> eframe::Result<()> {
    match Args::parse().command {
        Some(Command::Install {
            channel,
            print_root,
        }) => {
            let report =
                vapor_installer::standalone::install_latest(&channel).unwrap_or_else(|error| {
                    eprintln!("Vapor installation failed: {error}");
                    std::process::exit(1);
                });
            if print_root {
                println!("{}", report.release_root.display());
            } else {
                println!(
                    "Vapor {} is active from {} ({} / {}).{}",
                    report.version,
                    report.release_root.display(),
                    report.channel,
                    report.platform,
                    if report.already_installed {
                        " The verified version was already installed."
                    } else {
                        ""
                    }
                );
            }
            Ok(())
        }
        Some(Command::Repair { handoff_worker }) => {
            if !handoff_worker {
                if let Some(log) = vapor_installer::standalone::schedule_maintenance_handoff(
                    vapor_installer::standalone::StandaloneMaintenanceAction::Repair,
                )
                .unwrap_or_else(|error| {
                    eprintln!("Vapor repair could not be scheduled: {error}");
                    std::process::exit(1);
                }) {
                    println!(
                        "Vapor repair will finish after this process closes. Result log: {}",
                        log.display()
                    );
                    return Ok(());
                }
            }
            let report = vapor_installer::standalone::repair_latest().unwrap_or_else(|error| {
                eprintln!("Vapor repair failed: {error}");
                std::process::exit(1);
            });
            println!("Vapor {} was repaired and activated.", report.version);
            Ok(())
        }
        Some(Command::Uninstall {
            confirm,
            handoff_worker,
        }) => {
            if !confirm {
                eprintln!(
                    "No files were removed. Repeat with --confirm to remove Vapor program files while preserving user data."
                );
                std::process::exit(2);
            }
            if !handoff_worker {
                if let Some(log) = vapor_installer::standalone::schedule_maintenance_handoff(
                    vapor_installer::standalone::StandaloneMaintenanceAction::Uninstall,
                )
                .unwrap_or_else(|error| {
                    eprintln!("Vapor removal could not be scheduled: {error}");
                    std::process::exit(1);
                }) {
                    println!(
                        "Vapor removal will finish after this process closes. Result log: {}",
                        log.display()
                    );
                    return Ok(());
                }
            }
            vapor_installer::standalone::uninstall_app().unwrap_or_else(|error| {
                eprintln!("Vapor removal failed: {error}");
                std::process::exit(1);
            });
            println!("Vapor program files were removed. User data was preserved.");
            Ok(())
        }
        None => vapor_gui::run(GuiMode::Setup),
    }
}
