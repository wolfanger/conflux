//! Rusty Teams for GNOME: a GTK 4 + libadwaita frontend on top of the shared Teams backend crates
//! (`session`, `browser`, `graph`, `chatsvc`, `store`, `teams-core`). The GPUI app in `crates/app`
//! is left untouched; this binary only reuses the backend.

mod application;
mod backend;
mod format;
mod markup;
mod runtime;
mod settings;
mod ui;

use clap::Parser;

/// Reverse-DNS application id: desktop file, notifications and single-instance name derive from it.
pub const APP_ID: &str = "io.github.rustyteams.Gnome";
pub const APP_NAME: &str = "Rusty Teams";
/// Account name used when `--account` is not given: keeps this app's cache and sign-in browser
/// profile apart from the GPUI app's, so both can be installed side by side.
const DEFAULT_ACCOUNT: &str = "gnome";

#[derive(Parser, Debug, Clone)]
#[command(
    name = "rusty-teams-gnome",
    version,
    about = "Microsoft Teams client for GNOME"
)]
pub struct Arguments {
    /// Run with built-in demo data. Needs no Teams account and sends nothing.
    #[arg(long)]
    pub demo: bool,
    /// Account name: its own cache and sign-in browser profile (lowercase letters, digits, - and _).
    #[arg(long)]
    pub account: Option<String>,
    /// Start without showing the window (used when started on login).
    #[arg(long)]
    pub background: bool,
}

fn main() -> gtk::glib::ExitCode {
    env_logger::Builder::from_env(
        env_logger::Env::default().default_filter_or("teams_gnome=info,warn"),
    )
    .init();
    let arguments = Arguments::parse();
    if !arguments.demo {
        let name = arguments.account.as_deref().unwrap_or(DEFAULT_ACCOUNT);
        let name = if arguments.account.is_some() {
            format!("{DEFAULT_ACCOUNT}-{name}")
        } else {
            name.to_owned()
        };
        if let Err(error) = store::account::select(&name) {
            eprintln!("invalid account name: {error}");
            return gtk::glib::ExitCode::FAILURE;
        }
    }
    application::run(arguments)
}
