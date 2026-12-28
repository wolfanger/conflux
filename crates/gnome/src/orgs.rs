//! The organizations of the signed-in account and which one the window shows, after Rusty Teams'
//! `crates/app-base/src/orgs.rs` (the file and its format) and `crates/app-state/src/org_actions.rs`
//! (the switcher's rules).
//!
//! The home tenant keeps `cache.sqlite3`; a guest tenant gets `cache-<tenant id>.sqlite3` beside
//! it, so each organization has its own cache. `orgs.json` names the open one for the next start.

use crate::i18n::{gettext, tr};
use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

pub const ORGS_FILE: &str = "orgs.json";
pub const HOME_DATABASE: &str = "cache.sqlite3";
/// Rusty Teams' `status_menu.org_sign_in`, the tooltip of the warning sign.
pub fn sign_in_problem() -> String {
    gettext("There was a problem with this organization. Switch to learn more.")
}

/// The tooltip of the muted sign on an org whose live updates the proxy in front of the browser
/// blocks, after Rusty Teams' `status_menu.org_live_blocked`. Conflux counts other orgs' new
/// messages rather than notifying, so it names the count.
pub fn live_blocked() -> String {
    gettext(
        "New messages from this organization are not counted. Your \
         organization's network blocks them. Switch to see new messages.",
    )
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Org {
    pub id: String,
    pub name: String,
    /// Another org than the account's home org, so it needs its own tokens and cache: a tenant
    /// the account is a guest in, or a second tenant it is a member of (`member`).
    pub guest: bool,
    /// The account is a member of this other org, not a guest (Rusty Teams #1228). It is opened,
    /// watched and cached like a guest org; only the name shown differs.
    #[serde(default)]
    pub member: bool,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Orgs {
    /// Tenant id of the org the window shows; `None` is the home tenant.
    pub active: Option<String>,
    pub list: Vec<Org>,
}

/// `orgs.json` in the account's folder.
pub fn path() -> PathBuf {
    crate::paths::data_dir().join(ORGS_FILE)
}

impl Orgs {
    /// A missing or unreadable file is the home tenant with no known orgs.
    pub fn load(path: &Path) -> Orgs {
        std::fs::read(path)
            .ok()
            .and_then(|bytes| serde_json::from_slice(&bytes).ok())
            .unwrap_or_default()
    }

    pub fn save(&self, path: &Path) -> std::io::Result<()> {
        let bytes = serde_json::to_vec_pretty(self).map_err(std::io::Error::other)?;
        std::fs::write(path, bytes)
    }

    /// The active org when it is a guest tenant, the only case that needs its own tokens and cache.
    pub fn active_guest(&self) -> Option<&Org> {
        let active = self.active.as_deref()?;
        self.list
            .iter()
            .find(|org| org.guest && org.id == active && is_tenant_id(&org.id))
    }

    pub fn is_active(&self, org: &Org) -> bool {
        match self.active_guest() {
            Some(active) => active.id == org.id,
            // The home tenant only, listed first: another tenant where the account is a
            // member is not the open one.
            None => self
                .list
                .iter()
                .find(|org| !org.guest)
                .is_some_and(|home| home.id == org.id),
        }
    }

    pub fn database_file(&self) -> String {
        match self.active_guest() {
            Some(org) => format!("cache-{}.sqlite3", org.id),
            None => HOME_DATABASE.to_owned(),
        }
    }

    /// Takes the account's current org list; an active org that is gone falls back to home.
    /// `false` when nothing changed.
    pub fn replace_list(&mut self, list: Vec<Org>) -> bool {
        if self.list == list {
            return false;
        }
        self.list = list;
        if self.active_guest().is_none() {
            self.active = None;
        }
        true
    }

    pub fn activate(&mut self, org: &Org) {
        self.active = org.guest.then(|| org.id.clone());
    }

    /// Orgs to offer in the account menu; a single org needs no switcher, like Teams.
    pub fn switchable(&self) -> &[Org] {
        if self.list.len() > 1 { &self.list } else { &[] }
    }

    /// Guest orgs that are not open: their sign-in pages left in the browser can go.
    pub fn other_guests(&self) -> Vec<String> {
        if self.active_guest().is_some() {
            return Vec::new();
        }
        self.list
            .iter()
            .filter(|org| org.guest)
            .map(|org| org.id.clone())
            .collect()
    }
}

/// Tenant ids are GUIDs; anything else must not end up in a file name.
pub fn is_tenant_id(id: &str) -> bool {
    !id.is_empty()
        && id
            .chars()
            .all(|character| character.is_ascii_hexdigit() || character == '-')
}

/// How the menu names an org: "Name (Guest)" for a guest org, as Teams does.
pub fn label(org: &Org) -> String {
    if org.guest && !org.member {
        tr!("{name} (Guest)", name = org.name)
    } else {
        org.name.clone()
    }
}

/// "Back to <home org>" while a guest org is open: the home org's id and the label.
pub fn back_to_home(orgs: &Orgs) -> Option<(String, String)> {
    orgs.active_guest()?;
    let home = orgs.list.iter().find(|org| !org.guest)?;
    Some((home.id.clone(), tr!("Back to {name}", name = home.name)))
}

/// What the window learned about the orgs that are not open since it opened.
#[derive(Debug, Clone, Default)]
pub struct Marks {
    /// Chats with new messages per org.
    unread: HashMap<String, HashSet<String>>,
    /// Orgs that refuse to renew their session until the user signs in.
    sign_in: HashSet<String>,
    /// Orgs whose live updates the proxy in front of the browser blocks.
    live_blocked: HashSet<String>,
}

impl Marks {
    /// A new chat message in another org. `false` if that chat was counted already.
    pub fn message(&mut self, org_id: &str, conversation_id: &str) -> bool {
        self.unread
            .entry(org_id.to_owned())
            .or_default()
            .insert(conversation_id.to_owned())
    }

    /// `false` when nothing changed.
    pub fn sign_in(&mut self, org_id: &str, needed: bool) -> bool {
        if needed {
            self.sign_in.insert(org_id.to_owned())
        } else {
            self.sign_in.remove(org_id)
        }
    }

    /// `false` when nothing changed.
    pub fn live_blocked(&mut self, org_id: &str, blocked: bool) -> bool {
        if blocked {
            self.live_blocked.insert(org_id.to_owned())
        } else {
            self.live_blocked.remove(org_id)
        }
    }

    /// Chats with new messages in `org` since the window opened; zero for the open org.
    pub fn unread_count(&self, orgs: &Orgs, org: &Org) -> usize {
        if orgs.is_active(org) {
            return 0;
        }
        self.unread.get(&org.id).map_or(0, HashSet::len)
    }

    /// Teams marks an org that needs the user to sign in again with a warning sign; never the
    /// open one.
    pub fn needs_sign_in(&self, orgs: &Orgs, org: &Org) -> bool {
        !orgs.is_active(org) && self.sign_in.contains(&org.id)
    }

    /// No new messages are counted from `org`: the proxy in front of the browser blocks its live
    /// updates. Never the open org, and the sign-in warning says more, so this one only counts
    /// without it (Rusty Teams' `org_live_blocked`).
    pub fn is_live_blocked(&self, orgs: &Orgs, org: &Org) -> bool {
        !orgs.is_active(org)
            && !self.needs_sign_in(orgs, org)
            && self.live_blocked.contains(&org.id)
    }

    /// Whether any org in the switcher needs the user to sign in again.
    pub fn any_needs_sign_in(&self, orgs: &Orgs) -> bool {
        orgs.switchable()
            .iter()
            .any(|org| self.needs_sign_in(orgs, org))
    }
}

/// One line of the switcher.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Row {
    pub id: String,
    pub label: String,
    pub active: bool,
    pub unread: usize,
    pub sign_in: bool,
    pub live_blocked: bool,
}

/// The switcher's lines; none for a single org.
pub fn rows(orgs: &Orgs, marks: &Marks) -> Vec<Row> {
    orgs.switchable()
        .iter()
        .map(|org| Row {
            id: org.id.clone(),
            label: label(org),
            active: orgs.is_active(org),
            unread: marks.unread_count(orgs, org),
            sign_in: marks.needs_sign_in(orgs, org),
            live_blocked: marks.is_live_blocked(orgs, org),
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn org(id: &str, name: &str, guest: bool) -> Org {
        Org {
            id: id.into(),
            name: name.into(),
            guest,
            member: false,
        }
    }

    fn two() -> Orgs {
        Orgs {
            active: None,
            list: vec![
                org("aaaa-01", "Contoso", false),
                org("bbbb-02", "Northwind Traders", true),
            ],
        }
    }

    #[test]
    fn a_guest_org_gets_its_own_cache_and_home_keeps_the_old_one() {
        let mut orgs = two();
        assert_eq!(orgs.database_file(), "cache.sqlite3");
        assert!(orgs.is_active(&orgs.list[0].clone()));
        orgs.activate(&orgs.list[1].clone());
        assert_eq!(orgs.database_file(), "cache-bbbb-02.sqlite3");
        assert!(orgs.is_active(&orgs.list[1].clone()));
        assert!(!orgs.is_active(&orgs.list[0].clone()));
        orgs.activate(&orgs.list[0].clone());
        assert_eq!(orgs.active, None);
    }

    #[test]
    fn an_unknown_or_unsafe_active_org_is_the_home_tenant() {
        let mut orgs = Orgs {
            active: Some("../evil".into()),
            list: vec![org("../evil", "Evil", true)],
        };
        assert_eq!(orgs.database_file(), "cache.sqlite3");
        orgs.active = Some("bbbb-02".into());
        assert!(orgs.replace_list(vec![org("aaaa-01", "Contoso", false)]));
        assert_eq!(orgs.active, None);
        assert!(!orgs.replace_list(vec![org("aaaa-01", "Contoso", false)]));
    }

    #[test]
    fn the_file_keeps_the_open_org_for_the_next_start() {
        let folder = tempfile::tempdir().unwrap();
        let file = folder.path().join(ORGS_FILE);
        assert_eq!(Orgs::load(&file), Orgs::default());
        let mut orgs = two();
        orgs.activate(&orgs.list[1].clone());
        orgs.save(&file).unwrap();
        assert_eq!(Orgs::load(&file), orgs);
        std::fs::write(&file, b"not json").unwrap();
        assert_eq!(Orgs::load(&file), Orgs::default());
    }

    #[test]
    fn only_the_home_tenant_is_open_among_member_tenants() {
        let mut orgs = two();
        orgs.list.push(org("cccc-03", "Partner", false));
        let open: Vec<_> = rows(&orgs, &Marks::default())
            .into_iter()
            .filter(|row| row.active)
            .map(|row| row.id)
            .collect();
        assert_eq!(open, ["aaaa-01"]);
    }

    #[test]
    fn another_org_the_account_is_a_member_of_opens_on_its_own_without_the_guest_label() {
        let mut orgs = two();
        orgs.list.push(Org {
            member: true,
            ..org("cccc-03", "Partner", true)
        });
        let member = orgs.list[2].clone();
        assert_eq!(label(&member), "Partner");
        assert_eq!(label(&orgs.list[1]), "Northwind Traders (Guest)");
        orgs.activate(&member);
        assert_eq!(orgs.database_file(), "cache-cccc-03.sqlite3");
        assert!(orgs.is_active(&member));
        assert_eq!(
            back_to_home(&orgs),
            Some(("aaaa-01".to_owned(), "Back to Contoso".to_owned()))
        );
    }

    #[test]
    fn a_single_org_gets_no_switcher() {
        let mut orgs = two();
        orgs.list.truncate(1);
        assert!(orgs.switchable().is_empty());
        assert!(rows(&orgs, &Marks::default()).is_empty());
        assert_eq!(rows(&two(), &Marks::default()).len(), 2);
    }

    #[test]
    fn guest_orgs_are_named_as_guests_and_the_open_one_is_checked() {
        let mut orgs = two();
        orgs.activate(&orgs.list[1].clone());
        let rows = rows(&orgs, &Marks::default());
        assert_eq!(rows[0].label, "Contoso");
        assert!(!rows[0].active);
        assert_eq!(rows[1].label, "Northwind Traders (Guest)");
        assert!(rows[1].active);
    }

    #[test]
    fn unread_chats_are_counted_once_and_never_for_the_open_org() {
        let orgs = two();
        let mut marks = Marks::default();
        assert!(marks.message("bbbb-02", "chat-1"));
        assert!(!marks.message("bbbb-02", "chat-1"));
        assert!(marks.message("bbbb-02", "chat-2"));
        assert!(marks.message("aaaa-01", "chat-3"));
        let shown = rows(&orgs, &marks);
        assert_eq!(shown[0].unread, 0);
        assert_eq!(shown[1].unread, 2);
    }

    #[test]
    fn an_org_that_refuses_its_session_is_marked_until_it_works_again() {
        let mut orgs = two();
        let guest = orgs.list[1].clone();
        let mut marks = Marks::default();
        assert!(!marks.any_needs_sign_in(&orgs));
        assert!(marks.sign_in("bbbb-02", true));
        assert!(!marks.sign_in("bbbb-02", true));
        assert!(marks.needs_sign_in(&orgs, &guest));
        assert!(marks.any_needs_sign_in(&orgs));
        // The open org is never marked.
        orgs.activate(&guest);
        assert!(!marks.needs_sign_in(&orgs, &guest));
        assert!(!marks.any_needs_sign_in(&orgs));
        orgs.active = None;
        assert!(marks.sign_in("bbbb-02", false));
        assert!(!marks.any_needs_sign_in(&orgs));
    }

    #[test]
    fn an_org_the_proxy_blocks_is_marked_until_it_works_again() {
        let mut orgs = two();
        let guest = orgs.list[1].clone();
        let mut marks = Marks::default();
        assert!(marks.live_blocked("bbbb-02", true));
        assert!(!marks.live_blocked("bbbb-02", true));
        assert!(marks.is_live_blocked(&orgs, &guest));
        assert!(rows(&orgs, &marks)[1].live_blocked);
        // A sign-in warning wins: two signs on one org say nothing more.
        marks.sign_in("bbbb-02", true);
        assert!(!marks.is_live_blocked(&orgs, &guest));
        marks.sign_in("bbbb-02", false);
        assert!(marks.is_live_blocked(&orgs, &guest));
        // The open org is never marked.
        orgs.activate(&guest);
        assert!(!marks.is_live_blocked(&orgs, &guest));
        orgs.active = None;
        assert!(marks.live_blocked("bbbb-02", false));
        assert!(!marks.is_live_blocked(&orgs, &guest));
    }

    #[test]
    fn the_way_home_is_offered_only_in_a_guest_org() {
        let mut orgs = two();
        assert_eq!(back_to_home(&orgs), None);
        assert_eq!(orgs.other_guests(), ["bbbb-02"]);
        orgs.activate(&orgs.list[1].clone());
        assert_eq!(
            back_to_home(&orgs),
            Some(("aaaa-01".to_owned(), "Back to Contoso".to_owned()))
        );
        assert!(orgs.other_guests().is_empty());
    }
}
