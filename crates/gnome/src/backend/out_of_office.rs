//! Automatic replies in Outlook's mailbox settings (`/me/mailboxSettings`), as Teams' "Schedule
//! out of office" keeps them. The scope is upstream's for the same settings
//! (`crates/graph/src/mailbox.rs`): `MailboxSettings.Read` is not granted to the Teams client,
//! `ReadWrite` is.

use session::{GRAPH, Method, Scope};

use crate::i18n::gettext;
use crate::out_of_office::{self, AutomaticReplies};

const SCOPE: &str = "MailboxSettings.ReadWrite";
pub fn load_failed() -> String {
    gettext("Automatic replies could not be read")
}

pub fn save_failed() -> String {
    gettext("Automatic replies were not saved")
}

fn url(select: bool) -> String {
    let url = format!("{GRAPH}/v1.0/me/mailboxSettings");
    if select {
        format!("{url}?$select=automaticRepliesSetting,timeZone")
    } else {
        url
    }
}

pub(super) async fn load(graph: &graph::Graph) -> Result<AutomaticReplies, String> {
    let answer = graph
        .session()
        .request(Method::Get, &url(true), &Scope::graph(SCOPE), None)
        .await
        .map_err(|error| {
            log::warn!("automatic replies not read: {error}");
            load_failed()
        })?;
    out_of_office::parse(&answer.body, chrono::Utc::now()).ok_or_else(|| {
        log::warn!("automatic replies missing in the mailbox settings");
        load_failed()
    })
}

/// One save at a time, in the order they were asked for (tokio's lock is fair): two dialogs
/// (Preferences and the status menu) saving at once must not cross on the way to Outlook.
pub(super) static SAVES: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());

pub(super) async fn save(graph: &graph::Graph, replies: &AutomaticReplies) -> Result<(), String> {
    let _turn = SAVES.lock().await;
    graph
        .session()
        .request(
            Method::Patch,
            &url(false),
            &Scope::graph(SCOPE),
            Some(out_of_office::body(replies)),
        )
        .await
        .map(|_| ())
        .map_err(|error| {
            log::warn!("automatic replies not saved: {error}");
            save_failed()
        })
}
