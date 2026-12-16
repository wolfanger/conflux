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
}
