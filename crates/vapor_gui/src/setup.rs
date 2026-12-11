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
        /// Explicit absolute directory that will own the complete Vapor installation.
        #[arg(long, value_name = "DIRECTORY")]
        root: std::path::PathBuf,
        #[arg(long, conflicts_with = "bundle")]
        channel: Option<String>,
        /// Install the signed candidate from its local immutable bundle.
        #[arg(long, value_name = "DIRECTORY", conflicts_with = "channel")]
        bundle: Option<std::path::PathBuf>,
        /// Print only the canonical installed release root for automation.
        #[arg(long, conflicts_with = "print_root_file")]
        print_root: bool,
        /// Write the canonical installed release root for automation that cannot capture GUI stdout.
        #[arg(long, value_name = "PATH", conflicts_with = "print_root")]
        print_root_file: Option<std::path::PathBuf>,
    },
    /// Repair the active stable Vapor release.
    Repair {
        /// Explicitly select the existing Vapor root; omitted only for legacy installations.
        #[arg(long, value_name = "DIRECTORY")]
        root: Option<std::path::PathBuf>,
        /// Repair from the exact signed release bundle selected by the caller.
        #[arg(long, value_name = "DIRECTORY")]
        bundle: Option<std::path::PathBuf>,
        #[arg(long, hide = true)]
        handoff_worker: bool,
    },
    /// Remove the standalone Vapor program files while preserving the selected root data.
    Uninstall {
        /// Explicitly select the existing Vapor root; omitted only for legacy installations.
        #[arg(long, value_name = "DIRECTORY")]
        root: Option<std::path::PathBuf>,
        #[arg(long)]
        confirm: bool,
        #[arg(long, hide = true)]
        handoff_worker: bool,
    },
}

fn main() -> eframe::Result<()> {
    match Args::parse().command {
        Some(Command::Install {
            root,
            channel,
            bundle,
            print_root,
            print_root_file,
        }) => {
            let report = match bundle {
                Some(bundle) => vapor_installer::standalone::install_bundle_at(&bundle, &root),
                None => vapor_installer::standalone::install_latest_at(
                    channel.as_deref().unwrap_or("stable"),
                    &root,
                ),
            }
            .unwrap_or_else(|error| {
                eprintln!("Vapor installation failed: {error}");
                std::process::exit(1);
            });
            if let Some(path) = print_root_file {
                std::fs::write(&path, format!("{}\n", report.release_root.display()))
                    .unwrap_or_else(|error| {
                        eprintln!(
                            "could not write installed Vapor root to {}: {error}",
                            path.display()
                        );
                        std::process::exit(1);
                    });
            } else if print_root {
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
        Some(Command::Repair {
            root,
            bundle,
            handoff_worker,
        }) => {
            if !handoff_worker {
                if let Some(log) = vapor_installer::standalone::schedule_maintenance_handoff(
                    vapor_installer::standalone::StandaloneMaintenanceAction::Repair,
                    bundle.as_deref(),
                    root.as_deref(),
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
            let report = match (bundle, root.as_deref()) {
                (Some(bundle), Some(root)) => {
                    vapor_installer::standalone::repair_bundle_at(&bundle, root)
                }
                (Some(bundle), None) => vapor_installer::standalone::repair_bundle(&bundle),
                (None, Some(root)) => vapor_installer::standalone::repair_latest_at(root),
                (None, None) => vapor_installer::standalone::repair_latest(),
            }
            .unwrap_or_else(|error| {
                eprintln!("Vapor repair failed: {error}");
                std::process::exit(1);
            });
            println!("Vapor {} was repaired and activated.", report.version);
            Ok(())
        }
        Some(Command::Uninstall {
            root,
            confirm,
            handoff_worker,
        }) => {
            if !confirm {
                eprintln!(
                    "No files were removed. Repeat with --confirm to remove the standalone Vapor program files while preserving root data."
                );
                std::process::exit(2);
            }
            if !handoff_worker {
                if let Some(log) = vapor_installer::standalone::schedule_maintenance_handoff(
                    vapor_installer::standalone::StandaloneMaintenanceAction::Uninstall,
                    None,
                    root.as_deref(),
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
            let result = match root.as_deref() {
                Some(root) => vapor_installer::standalone::uninstall_app_at(root),
                None => vapor_installer::standalone::uninstall_app(),
            };
            result.unwrap_or_else(|error| {
                eprintln!("Vapor removal failed: {error}");
                std::process::exit(1);
            });
            println!("The standalone Vapor program files were removed. Root data was preserved.");
            Ok(())
        }
        None => vapor_gui::run(GuiMode::Setup),
    }
}

#[cfg(test)]
mod tests {
    use super::Args;
    use clap::Parser;

    #[test]
    fn install_accepts_a_root_output_file_for_consoleless_callers() {
        let parsed = Args::try_parse_from([
            "vapor-setup",
            "install",
            "--root",
            "C:/Vapor Root",
            "--channel",
            "stable",
            "--print-root-file",
            "vapor-root.txt",
        ]);
        assert!(parsed.is_ok());
    }

    #[test]
    fn install_rejects_two_root_output_modes() {
        let parsed = Args::try_parse_from([
            "vapor-setup",
            "install",
            "--root",
            "C:/Vapor Root",
            "--print-root",
            "--print-root-file",
            "vapor-root.txt",
        ]);
        assert!(parsed.is_err());
    }

    #[test]
    fn install_accepts_a_signed_local_bundle() {
        let parsed = Args::try_parse_from([
            "vapor-setup",
            "install",
            "--root",
            "C:/Vapor Root",
            "--bundle",
            "release-bundle",
        ]);
        assert!(parsed.is_ok());
    }

    #[test]
    fn install_rejects_a_channel_and_bundle_together() {
        let parsed = Args::try_parse_from([
            "vapor-setup",
            "install",
            "--root",
            "C:/Vapor Root",
            "--channel",
            "stable",
            "--bundle",
            "release-bundle",
        ]);
        assert!(parsed.is_err());
    }

    #[test]
    fn repair_accepts_a_signed_local_bundle() {
        let parsed = Args::try_parse_from([
            "vapor-setup",
            "repair",
            "--root",
            "C:/Vapor Root",
            "--bundle",
            "release-bundle",
        ]);
        assert!(parsed.is_ok());
    }

    #[test]
    fn install_requires_an_explicit_root() {
        let parsed = Args::try_parse_from(["vapor-setup", "install", "--channel", "stable"]);
        assert!(parsed.is_err());
    }

    #[test]
    fn repair_and_uninstall_accept_explicit_roots() {
        assert!(Args::try_parse_from(["vapor-setup", "repair", "--root", "D:/Vapor Root"]).is_ok());
        assert!(
            Args::try_parse_from([
                "vapor-setup",
                "uninstall",
                "--root",
                "D:/Vapor Root",
                "--confirm"
            ])
            .is_ok()
        );
    }
}
