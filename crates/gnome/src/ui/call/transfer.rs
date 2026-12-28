//! "Transfer Call", as Rusty Teams offers it: the people of your 1:1 chats with a search, each
//! with "Transfer Now" (blind) and "Consult First" (call them while the first call waits on
//! hold, then transfer).

use std::rc::Rc;

use adw::prelude::*;

use crate::calls::TransferCandidate;
use crate::i18n::gettext;
use crate::ui::Ctx;

pub enum Choice {
    Now(TransferCandidate),
    ConsultFirst(TransferCandidate),
}

pub fn show(
    parent: &impl IsA<gtk::Widget>,
    context: &Ctx,
    candidates: Vec<TransferCandidate>,
    chosen: impl Fn(Choice) + 'static,
) {
    let dialog = adw::Dialog::builder()
        .title(gettext("Transfer Call"))
        .content_width(420)
        .content_height(480)
        .build();
    let chosen = Rc::new(chosen);
    let search = gtk::SearchEntry::builder()
        .placeholder_text(gettext("Search people"))
        .margin_start(12)
        .margin_end(12)
        .margin_top(6)
        .margin_bottom(6)
        .build();
    let list = gtk::ListBox::builder()
        .selection_mode(gtk::SelectionMode::None)
        .css_classes(["boxed-list"])
        .valign(gtk::Align::Start)
        .margin_start(12)
        .margin_end(12)
        .margin_top(6)
        .margin_bottom(12)
        .build();
    let names: Vec<String> = candidates
        .iter()
        .map(|candidate| candidate.person.name.to_lowercase())
        .collect();
    for candidate in candidates {
        let row = adw::ActionRow::builder()
            .title(&candidate.person.name)
            .title_lines(1)
            .use_markup(false)
            .build();
        row.add_prefix(&context.avatar(candidate.person.user_id(), &candidate.person.name, 32));
        let consult = gtk::Button::builder()
            .label(gettext("Consult First"))
            .valign(gtk::Align::Center)
            .css_classes(["flat"])
            .build();
        let now = gtk::Button::builder()
            .label(gettext("Transfer Now"))
            .valign(gtk::Align::Center)
            .css_classes(["suggested-action"])
            .build();
        row.add_suffix(&consult);
        row.add_suffix(&now);
        for (button, consult_first) in [(&consult, true), (&now, false)] {
            let (chosen, dialog, candidate) = (chosen.clone(), dialog.clone(), candidate.clone());
            button.connect_clicked(move |_| {
                dialog.close();
                chosen(if consult_first {
                    Choice::ConsultFirst(candidate.clone())
                } else {
                    Choice::Now(candidate.clone())
                });
            });
        }
        list.append(&row);
    }
    {
        let list = list.clone();
        search.connect_search_changed(move |entry| {
            let query = entry.text().trim().to_lowercase();
            let mut index = 0;
            while let Some(row) = list.row_at_index(index) {
                let shown = names
                    .get(index as usize)
                    .is_some_and(|name| name.contains(&query));
                row.set_visible(shown);
                index += 1;
            }
        });
    }
    let scroller = gtk::ScrolledWindow::builder()
        .hscrollbar_policy(gtk::PolicyType::Never)
        .vexpand(true)
        .child(&list)
        .build();
    let content = gtk::Box::builder()
        .orientation(gtk::Orientation::Vertical)
        .build();
    content.append(&search);
    content.append(&scroller);
    let view = adw::ToolbarView::new();
    view.add_top_bar(&adw::HeaderBar::new());
    view.set_content(Some(&content));
    dialog.set_child(Some(&view));
    dialog.present(Some(parent));
    search.grab_focus();
}
