//! teams-rs-gnome: a GNOME (GTK 4 + libadwaita) Microsoft Teams client. The Teams backend crates
//! (`session`, `browser`, `graph`, `chatsvc`, `store`, `teams-core`) come from Rusty Teams; this
//! crate is the app around them.

mod application;
mod backend;
mod calendar;
mod calls;
mod files;
mod format;
mod markup;
mod paths;
mod runtime;
mod settings;
mod status;
mod typing;
mod ui;

use clap::Parser;

/// Reverse-DNS application id: desktop file, notifications and single-instance name derive from it.
pub const APP_ID: &str = "io.github.teamsrsgnome.TeamsRs";
pub const APP_NAME: &str = "Teams RS";
/// The project name: binary, folders and the sign-in browser profile use it.
pub const PROJECT: &str = "teams-rs-gnome";

#[derive(Parser, Debug, Clone)]
#[command(
    name = "teams-rs-gnome",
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
        env_logger::Env::default().default_filter_or("teams_rs_gnome=info,warn"),
    )
    .init();
    let arguments = Arguments::parse();
    if !arguments.demo
        && let Err(error) = paths::set_account(arguments.account.as_deref())
    {
        eprintln!("{error}");
        return gtk::glib::ExitCode::FAILURE;
    }
    application::run(arguments)
}
