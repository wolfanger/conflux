//! Which links from Teams data the desktop may open, after Rusty Teams' `openable_url`
//! (`crates/app-base/src/open_link.rs`, ported: that crate pulls in GPUI). Web, mail, phone and
//! Teams links open; Office and OneNote links only for an https document; files, shares and
//! other local handlers never, since a link in a message or a call is someone else's text.

use url::Url;

const WEB_SCHEMES: [&str; 2] = ["https", "http"];
const PLAIN_SCHEMES: [&str; 5] = ["mailto", "tel", "sip", "callto", "msteams"];
const OFFICE_SCHEMES: [&str; 8] = [
    "ms-word",
    "ms-excel",
    "ms-powerpoint",
    "ms-visio",
    "ms-access",
    "ms-project",
    "ms-publisher",
    "ms-infopath",
];

/// The link as it may be opened, or `None` when it must not be.
pub fn openable_url(raw: &str) -> Option<String> {
    let url = Url::parse(raw.trim()).ok()?;
    let scheme = url.scheme();
    let allowed = if WEB_SCHEMES.contains(&scheme) {
        url.host_str().is_some_and(|host| !host.is_empty())
    } else if PLAIN_SCHEMES.contains(&scheme) {
        url.host().is_none() && !url.path().contains('\\')
    } else if scheme == "onenote" {
        web_document(url.path()).is_some()
    } else if OFFICE_SCHEMES.contains(&scheme) {
        // Only `<command>[|<command>…]|u|<https document>`: other `|` arguments could hide a UNC path.
        matches!(
            url.path().split('|').collect::<Vec<_>>()[..],
            [ref commands @ .., "u", document]
                if !commands.is_empty()
                    && commands.iter().all(|command| {
                        !command.is_empty() && command.bytes().all(|b| b.is_ascii_alphanumeric())
                    })
                    && web_document(document).is_some()
        )
    } else {
        false
    };
    allowed.then(|| url.into())
}

/// The raw text must already be the parsed form: Office gets the raw text, so a form the
/// parser rewrites (`https:\\host\share`) would be checked as one thing and opened as another.
fn web_document(document: &str) -> Option<Url> {
    let parsed = Url::parse(document).ok()?;
    // Case-insensitive: the parser lowercases the host, which changes nothing Office sees.
    (parsed.scheme() == "https"
        && parsed.host_str().is_some()
        && parsed.as_str().eq_ignore_ascii_case(document))
    .then_some(parsed)
}

/// What a refused link is logged as: its scheme, not the link.
pub fn scheme_of(raw: &str) -> &str {
    raw.trim()
        .split_once(':')
        .map_or("no scheme", |(scheme, _)| scheme)
}

/// How long a message link waits for its message to arrive, as Rusty Teams' `LINK_WAIT`.
pub const LINK_WAIT: std::time::Duration = std::time::Duration::from_secs(60);

/// What a clicked Teams message link does, after Rusty Teams' `open_message_link` and
/// `open_pending_link` (`crates/ui/state/src/call/remote_command.rs`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum LinkJump {
    /// Not a message link, or a conversation this account does not list: the browser opens it.
    Browser,
    /// The conversation opens at `message_id`, or at `fallback_id` (the root post of a channel
    /// reply) when only that is there. `fetch` says how to get a message the cache lacks.
    Open {
        conversation_id: String,
        message_id: String,
        fallback_id: Option<String>,
        fetch: Option<LinkFetch>,
    },
}

/// How a message the cache does not hold yet is fetched.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum LinkFetch {
    /// A channel post with its replies (`open_channel_thread`, which opens an uncached post as
    /// Rusty Teams' `open_unloaded_post` does).
    Post { root_id: String },
    /// A chat's older pages, until the message is among them.
    Older,
}

/// `listed` is whether the sidebar lists the conversation and if it is a channel;
/// `cached(conversation_id, message_id)` whether the cache holds the message.
pub fn link_jump(
    link: &str,
    listed: impl Fn(&str) -> Option<bool>,
    cached: impl Fn(&str, &str) -> bool,
) -> LinkJump {
    let Some(target) = teams_core::parse_message_link(link) else {
        return LinkJump::Browser;
    };
    let Some(channel) = listed(&target.conversation_id) else {
        return LinkJump::Browser;
    };
    let conversation_id = target.conversation_id;
    let holds = |id: &str| cached(&conversation_id, id);
    let fetch = match (&target.parent_message_id, channel) {
        _ if holds(&target.message_id) => None,
        (Some(root_id), true) if holds(root_id) => None,
        (Some(root_id), true) => Some(LinkFetch::Post {
            root_id: root_id.clone(),
        }),
        (None, true) => Some(LinkFetch::Post {
            root_id: target.message_id.clone(),
        }),
        (_, false) => Some(LinkFetch::Older),
    };
    LinkJump::Open {
        conversation_id,
        message_id: target.message_id,
        fallback_id: target.parent_message_id.filter(|_| channel),
        fetch,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn web_mail_and_teams_links_open() {
        for url in [
            "https://contoso.sharepoint.com/x.pdf",
            "http://intranet.example/x",
            "https://whiteboard.microsoft.com/me/whiteboards/abc",
            "mailto:someone@example.com",
            "tel:+491234",
            "msteams:/l/chat/0/0",
            "onenote:https://contoso.sharepoint.com/n.one",
            "ms-word:ofe|u|https://contoso.sharepoint.com/a.docx",
            "ms-word:ofe|ofc|u|https://contoso.sharepoint.com/a.docx",
        ] {
            assert!(openable_url(url).is_some(), "{url}");
        }
    }

    #[test]
    fn files_shares_and_local_handlers_do_not_open() {
        for url in [
            "\\\\203.0.113.5\\s\\x.lnk",
            "file:///C:/Windows/System32/calc.exe",
            "file:///home/someone/.bashrc",
            "file://203.0.113.5/s/x.lnk",
            "smb://203.0.113.5/s/x",
            "search-ms:query=x&crumb=location:\\\\203.0.113.5\\s",
            "javascript:alert(1)",
            "ms-msdt:/id x",
            "ms-word:ofe|u|\\\\203.0.113.5\\s\\a.docx",
            "ms-word:ofe|u|\\\\203.0.113.5\\s\\a.docx|s|https://contoso.sharepoint.com/x",
            "ms-word:ofe|u|https://contoso.sharepoint.com/a.docx|u|\\\\203.0.113.5\\s\\a.docx",
            "ms-word:ofe|u|file:///C:/a.docx",
            "ms-word:ofe|u|https:\\\\203.0.113.5\\s\\a.docx",
            "ms-word:|u|https://contoso.sharepoint.com/a.docx",
            "ms-word:ofe|u|http://203.0.113.5/a.docx",
            "mailto:\\\\203.0.113.5\\s",
            "onenote:\\\\203.0.113.5\\s\\n.one",
            "onenote://203.0.113.5/s/n.one",
            "onenote:file:///C:/n.one",
            "C:\\Windows\\System32\\calc.exe",
            "/usr/bin/gnome-calculator",
            "",
        ] {
            assert!(openable_url(url).is_none(), "{url}");
        }
    }

    #[test]
    fn a_refused_link_is_named_by_its_scheme_only() {
        assert_eq!(scheme_of(" file:///home/someone/secret.txt"), "file");
        assert_eq!(scheme_of("no-colon-here"), "no scheme");
    }

    /// Every link Conflux hands to the desktop goes through `ui::files::open_in_browser`, which
    /// checks it here first.
    #[test]
    fn every_link_the_app_opens_is_checked() {
        let source = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("src");
        let mut offenders = Vec::new();
        visit(&source, &mut offenders);
        assert_eq!(
            offenders,
            ["src/ui/files.rs"],
            "open links with ui::files::open_in_browser"
        );
    }

    fn visit(directory: &std::path::Path, offenders: &mut Vec<String>) {
        let Ok(entries) = std::fs::read_dir(directory) else {
            return;
        };
        let mut entries: Vec<_> = entries.flatten().map(|entry| entry.path()).collect();
        entries.sort();
        for path in entries {
            if path.is_dir() {
                visit(&path, offenders);
                continue;
            }
            if path.extension().is_none_or(|extension| extension != "rs")
                || path.ends_with("src/open_link.rs")
            {
                continue;
            }
            let text = std::fs::read_to_string(&path).unwrap_or_default();
            let opens = ["UriLauncher::new(", "launch_default_for_uri", "show_uri("];
            if opens.iter().any(|call| text.contains(call)) {
                let root = std::path::Path::new(env!("CARGO_MANIFEST_DIR"));
                let relative = path.strip_prefix(root).unwrap_or(&path);
                offenders.push(relative.display().to_string());
            }
        }
    }

    const POST: &str = "https://teams.microsoft.com/l/message/19:ch@thread.tacv2/1791368000555?tenantId=t&parentMessageId=1791368000000";
    const CHAT: &str = "msteams:/l/message/19%3Aa%40thread.v2/1791368000000";

    fn channels(id: &str) -> Option<bool> {
        Some(id.ends_with("@thread.tacv2"))
    }

    const CHANNEL_ID: &str = "19:ch@thread.tacv2";
    const CHAT_ID: &str = "19:a@thread.v2";

    fn open(
        conversation_id: &str,
        message_id: &str,
        fallback: Option<&str>,
        fetch: Option<LinkFetch>,
    ) -> LinkJump {
        LinkJump::Open {
            conversation_id: conversation_id.into(),
            message_id: message_id.into(),
            fallback_id: fallback.map(str::to_owned),
            fetch,
        }
    }

    #[test]
    fn a_cached_chat_message_opens_without_a_fetch() {
        assert_eq!(
            link_jump(CHAT, channels, |_, _| true),
            open(CHAT_ID, "1791368000000", None, None)
        );
    }

    #[test]
    fn an_uncached_chat_message_reads_older_pages() {
        assert_eq!(
            link_jump(CHAT, channels, |_, _| false),
            open(CHAT_ID, "1791368000000", None, Some(LinkFetch::Older))
        );
    }

    #[test]
    fn a_channel_reply_opens_at_itself_or_its_cached_post() {
        assert_eq!(
            link_jump(POST, channels, |_, id| id == "1791368000555"),
            open(CHANNEL_ID, "1791368000555", Some("1791368000000"), None)
        );
        assert_eq!(
            link_jump(POST, channels, |_, id| id == "1791368000000"),
            open(CHANNEL_ID, "1791368000555", Some("1791368000000"), None)
        );
    }

    #[test]
    fn an_uncached_channel_reply_fetches_its_post() {
        assert_eq!(
            link_jump(POST, channels, |_, _| false),
            open(
                CHANNEL_ID,
                "1791368000555",
                Some("1791368000000"),
                Some(LinkFetch::Post {
                    root_id: "1791368000000".into()
                })
            )
        );
        let root = "https://teams.cloud.microsoft/l/message/19:ch@thread.tacv2/1791368000000";
        assert_eq!(
            link_jump(root, channels, |_, _| false),
            open(
                CHANNEL_ID,
                "1791368000000",
                None,
                Some(LinkFetch::Post {
                    root_id: "1791368000000".into()
                })
            )
        );
    }

    #[test]
    fn unknown_conversations_and_other_links_go_to_the_browser() {
        assert_eq!(link_jump(CHAT, |_| None, |_, _| true), LinkJump::Browser);
        for link in [
            "https://teams.microsoft.com/l/meetup-join/19%3ameeting_x%40thread.v2/0",
            "https://example.com/l/message/19:a@thread.v2/1791368000000",
            "https://teams.microsoft.com/l/chat/19:a@thread.v2/conversations",
        ] {
            assert_eq!(
                link_jump(link, channels, |_, _| true),
                LinkJump::Browser,
                "{link}"
            );
        }
    }
}
