mod config;
mod diff;
mod engine;
mod platform;
mod provider;
mod setup;
mod ui;

use clap::{Parser, Subcommand};

/// Fix, shorten, translate or explain selected text in any app.
#[derive(Parser)]
#[command(version)]
struct Cli {
    #[command(subcommand)]
    command: Command,
}

#[derive(Subcommand)]
enum Command {
    /// Listen for the configured hotkeys (X11)
    Daemon,
    /// Run one action on the selected text, e.g. `bettrwrite run fix`
    Run { action: String },
    /// Pick an action for the selected text from a menu
    Menu,
    /// Bring back the text from before the last replacement
    Undo,
    /// Create or update the configuration and start at login
    Setup(setup::SetupArgs),
    /// Remove the autostart entry, and optionally the configuration
    Uninstall(setup::UninstallArgs),
    /// Internal: show a window described by JSON on stdin
    #[command(hide = true)]
    Ui,
    /// Internal: own the clipboard until something else is copied
    #[command(hide = true)]
    ServeClipboard,
}

fn main() -> anyhow::Result<()> {
    match Cli::parse().command {
        Command::Daemon => engine::daemon(),
        Command::Run { action } => engine::run(&action),
        Command::Menu => engine::menu(),
        Command::Undo => engine::undo(),
        Command::Setup(args) => setup::setup(args),
        Command::Uninstall(args) => setup::uninstall(args),
        Command::Ui => ui::child_main(),
        Command::ServeClipboard => platform::serve_clipboard(),
    }
}
