//! Conflux: an unofficial GNOME (GTK 4 + libadwaita) Microsoft Teams client. The Teams backend crates
//! (`session`, `browser`, `graph`, `chatsvc`, `store`, `teams-core`) come from Rusty Teams; this
//! crate is the app around them.

mod account;
mod application;
mod attachment;
mod backend;
mod badge;
mod calendar;
mod calls;
mod demo_video;
mod files;
mod format;
mod gifs;
mod i18n;
mod markup;
mod migrate;
mod open_link;
mod orgs;
mod out_of_office;
mod paths;
mod recap;
mod reminders;
mod runtime;
mod settings;
mod status;
/// The catalogue of Rusty Teams, the same file: the stickers Teams has.
#[path = "../../ui/state/src/stickers.rs"]
mod stickers;
mod switch_account;
mod system_lines;
mod tray;
mod typing;
mod ui;

use clap::Parser;

/// Reverse-DNS application id: desktop file, notifications and single-instance name derive from it.
pub const APP_ID: &str = "io.github.wolfanger.Conflux";
pub const APP_NAME: &str = "Conflux";
/// The project name: binary, folders and the sign-in browser profile use it.
pub const PROJECT: &str = "conflux";
/// The Rusty Teams release whose backend Conflux is built on. Conflux has its own version
/// (crates/gnome/Cargo.toml); update this when merging a new upstream release.
pub const BASED_ON: &str = "Rusty Teams 0.13.0";

#[derive(Parser, Debug, Clone)]
#[command(
    name = "conflux",
    version,
    about = "An unofficial Microsoft Teams client"
)]
pub struct Arguments {
    /// Run with built-in demo data. Needs no Teams account and sends nothing.
    #[arg(long)]
    pub demo: bool,
    /// Run the demo as a personal Microsoft account: chats only, as Teams Free on teams.live.com.
    #[arg(long)]
    pub demo_personal: bool,
    /// Sign in with a personal Microsoft account (Teams Free on teams.live.com) in this account's
    /// folder. Without it the first start asks for the email and tells the two apart.
    #[arg(long)]
    pub personal: bool,
    /// Account name: its own cache and sign-in browser profile (lowercase letters, digits, - and _).
    #[arg(long)]
    pub account: Option<String>,
    /// Start without showing the window (used when started on login).
    #[arg(long)]
    pub background: bool,
}

fn main() -> gtk::glib::ExitCode {
    // Hidden helper mode: VA-API probes one GPU render node in this child process and exits,
    // before clap (which would refuse the flag) or any app setup, as in Rusty Teams.
    #[cfg(target_os = "linux")]
    {
        // `args_os`: an argument that is not UTF-8 reaches clap, which reports it, instead of
        // panicking here.
        let mut raw = std::env::args_os().skip(1);
        if raw.next().as_deref() == Some(std::ffi::OsStr::new(calling::vaapi_probe::PROBE_FLAG)) {
            calling::vaapi_probe::run_child(
                raw.next().as_deref().and_then(std::ffi::OsStr::to_str),
            );
        }
    }
    env_logger::Builder::from_env(
        env_logger::Env::default().default_filter_or("conflux=info,warn"),
    )
    .init();
    i18n::init();
    // Calls probe each VA-API render node in such a child first: a driver that crashes there
    // leaves video to the software codecs instead of taking the app down.
    #[cfg(target_os = "linux")]
    calling::vaapi_probe::install_subprocess_probe();
    let mut arguments = Arguments::parse();
    arguments.demo |= arguments.demo_personal;
    // The demo reads and writes none of the app's folders.
    if arguments.demo {
        settings::keep_in_memory();
    } else {
        migrate::run();
    }
    if !arguments.demo
        && let Err(error) = paths::set_account(arguments.account.as_deref())
    {
        eprintln!("{error}");
        return gtk::glib::ExitCode::FAILURE;
    }
    application::run(arguments)
}
