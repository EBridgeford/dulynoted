//! The page's one document, written with maud.
//!
//! It carries no data: the same bytes go to every visitor, which is what lets the service worker
//! cache it and the page open offline. Everything the list shows is cloned from a `<template>`
//! here and filled with `textContent`, so the markup and the sentences live in one place. The
//! hooks app.js selects are named once in [`hook`] and asserted against both sides by
//! `tests/page_document.rs`.
use maud::{DOCTYPE, Markup, html};

/// Every id and every `data-` attribute app.js selects.
///
/// The markup below and the binding in `web/app.js` cannot drift apart without
/// `tests/page_document.rs` failing: it checks that this document carries each name and that
/// app.js only reaches for names listed here.
pub mod hook {
    /// The status line in the header.
    pub const STATUS: &str = "status";
    /// The one notice line under the list.
    pub const NOTICE: &str = "notice";
    /// The new-note form, its textarea and its button.
    pub const COMPOSER: &str = "composer";
    pub const DRAFT: &str = "new-note";
    pub const ADD: &str = "add";
    /// The open/all filter pair.
    pub const FILTER_OPEN: &str = "filter-open";
    pub const FILTER_ALL: &str = "filter-all";
    /// The list the note rows are cloned into.
    pub const NOTES: &str = "notes";
    /// The pair panel, its code field and its button.
    pub const PAIR: &str = "pair";
    pub const PAIR_CODE: &str = "pair-code";
    pub const PAIR_SUBMIT: &str = "pair-submit";
    /// The unpair button in the footer.
    pub const UNPAIR: &str = "unpair";
    /// The row template, the in-place editor template and the delete-confirmation template.
    pub const ROW: &str = "note";
    pub const EDITOR: &str = "editor";
    pub const CONFIRM: &str = "confirm";

    /// On each status template: which state it paints.
    pub const DATA_STATUS: &str = "data-status";
    /// On each notice template: which notice it paints.
    pub const DATA_NOTICE: &str = "data-notice";
    /// The number of queued operations inside a status template.
    pub const DATA_COUNT: &str = "data-count";
    /// The device name inside the paired notice.
    pub const DATA_DEVICE: &str = "data-device";
    /// The note text button in a row.
    pub const DATA_TEXT: &str = "data-text";
    /// The meta line of a row and the three pieces that may show in it.
    pub const DATA_META: &str = "data-meta";
    pub const DATA_OUTCOME: &str = "data-outcome";
    pub const DATA_DONE: &str = "data-done";
    pub const DATA_PENDING: &str = "data-pending";
    /// The Done/Reopen button of a row and its two labels.
    pub const DATA_TOGGLE: &str = "data-toggle";
    pub const DATA_OPEN: &str = "data-open";
    pub const DATA_HANDLED: &str = "data-handled";
    /// The editor's textarea and its three buttons.
    pub const DATA_TEXTAREA: &str = "data-textarea";
    pub const DATA_SAVE: &str = "data-save";
    pub const DATA_CANCEL: &str = "data-cancel";
    pub const DATA_REMOVE: &str = "data-remove";
    /// The confirmation's two answers.
    pub const DATA_YES: &str = "data-yes";
    pub const DATA_NO: &str = "data-no";

    /// Every name above, for the test that walks the document.
    pub const ALL: &[&str] = &[
        STATUS,
        NOTICE,
        COMPOSER,
        DRAFT,
        ADD,
        FILTER_OPEN,
        FILTER_ALL,
        NOTES,
        PAIR,
        PAIR_CODE,
        PAIR_SUBMIT,
        UNPAIR,
        ROW,
        EDITOR,
        CONFIRM,
        DATA_STATUS,
        DATA_NOTICE,
        DATA_COUNT,
        DATA_DEVICE,
        DATA_TEXT,
        DATA_META,
        DATA_OUTCOME,
        DATA_DONE,
        DATA_PENDING,
        DATA_TOGGLE,
        DATA_OPEN,
        DATA_HANDLED,
        DATA_TEXTAREA,
        DATA_SAVE,
        DATA_CANCEL,
        DATA_REMOVE,
        DATA_YES,
        DATA_NO,
    ];
}

/// The one document served at `/`: the same for every visitor, with no data in it.
pub fn document() -> String {
    html! {
        (DOCTYPE)
        html lang="en" {
            (head())
            body {
                (header())
                main {
                    p id=(hook::NOTICE) class="notice" hidden {}
                    (composer())
                    (filters())
                    (list())
                    (pair_panel())
                    (footer())
                }
                (templates())
            }
        }
    }
    .into_string()
}

/// The head the phone needs: viewport with the safe areas, the home-screen metas, no inline
/// anything.
fn head() -> Markup {
    html! {
        head {
            meta charset="utf-8";
            meta name="viewport" content="width=device-width, initial-scale=1, viewport-fit=cover";
            title { "dulynoted" }
            meta name="theme-color" content="#11161d" media="(prefers-color-scheme: dark)";
            meta name="theme-color" content="#f4f2ec" media="(prefers-color-scheme: light)";
            meta name="description" content="Notes that sync to your own machine.";
            meta name="robots" content="noindex";
            meta name="apple-mobile-web-app-capable" content="yes";
            meta name="apple-mobile-web-app-title" content="dulynoted";
            meta name="apple-mobile-web-app-status-bar-style" content="default";
            link rel="manifest" href="/manifest.webmanifest";
            link rel="apple-touch-icon" href="/icon-180.png";
            link rel="icon" href="/icon.svg" type="image/svg+xml";
            link rel="stylesheet" href="/style.css";
            script type="module" src="/app.js" {}
        }
    }
}

fn header() -> Markup {
    html! {
        header class="bar" {
            h1 { "dulynoted" }
            // Empty on purpose: app.js paints it from the status templates below.
            p id=(hook::STATUS) class="status" role="status" aria-live="polite" {}
        }
    }
}

fn composer() -> Markup {
    html! {
        form id=(hook::COMPOSER) class="composer" autocomplete="off" {
            label class="visually-hidden" for=(hook::DRAFT) { "New note" }
            textarea id=(hook::DRAFT) name="new-note" rows="3"
                placeholder="New note - type or dictate" autocapitalize="sentences"
                autocomplete="off" spellcheck="true" {}
            button id=(hook::ADD) type="submit" class="primary" { "Add" }
        }
    }
}

fn filters() -> Markup {
    html! {
        div class="filters" role="group" aria-label="Show notes" {
            button id=(hook::FILTER_OPEN) type="button" aria-pressed="true" { "Open" }
            button id=(hook::FILTER_ALL) type="button" aria-pressed="false" { "All" }
        }
    }
}

/// Empty: every row is cloned from the row template below.
fn list() -> Markup {
    html! {
        ul id=(hook::NOTES) class="notes" {}
    }
}

fn pair_panel() -> Markup {
    html! {
        form id=(hook::PAIR) class="pair" hidden {
            h2 { "Pair this device" }
            p {
                "On the computer run: "
                code { "dulynoted pair <name>" }
                " and type the code shown."
            }
            label class="visually-hidden" for=(hook::PAIR_CODE) { "Pairing code" }
            input id=(hook::PAIR_CODE) name="pair-code" type="text" inputmode="text"
                autocapitalize="characters" autocomplete="off" autocorrect="off"
                spellcheck="false" placeholder="XXXXX-XXXXX";
            button id=(hook::PAIR_SUBMIT) type="submit" class="primary" { "Pair" }
        }
    }
}

fn footer() -> Markup {
    html! {
        footer class="tail" {
            button id=(hook::UNPAIR) type="button" { "Unpair this device" }
        }
    }
}

/// Everything repeated or conditional: the row, the editor, the confirmation, and the sentences
/// the status line and the notice show.
fn templates() -> Markup {
    html! {
        template id=(hook::ROW) {
            li class="note" {
                button type="button" class="note-text" data-text="" {}
                p class="note-meta" data-meta="" hidden {
                    span class="handled-outcome" data-outcome="" hidden {}
                    span data-done="" hidden { "Done" }
                    span data-pending="" hidden { "not sent yet" }
                }
                div class="note-actions" {
                    button type="button" data-toggle="" {
                        span data-open="" { "Done" }
                        span data-handled="" hidden { "Reopen" }
                    }
                }
            }
        }

        template id=(hook::EDITOR) {
            li class="note" {
                div class="editor" {
                    textarea rows="4" autocomplete="off" spellcheck="true" data-textarea="" {}
                    div class="note-actions" {
                        button type="button" class="primary" data-save="" { "Save" }
                        button type="button" data-cancel="" { "Cancel" }
                        button type="button" data-remove="" { "Delete" }
                    }
                }
            }
        }

        template id=(hook::CONFIRM) {
            li class="note" {
                p class="note-text" { "Really delete?" }
                div class="note-actions" {
                    button type="button" class="danger" data-yes="" { "Delete" }
                    button type="button" data-no="" { "Keep" }
                }
            }
        }

        template data-status="unpaired" {
            span { "Not paired" }
        }
        template data-status="synced" {
            span { "Synced" }
        }
        template data-status="waiting" {
            span data-count="" {}
            span { " waiting to send" }
        }
        template data-status="offline" {
            span { "Offline - " }
            span data-count="" {}
            span { " waiting" }
        }

        template data-notice="empty" {
            span { "A note needs some text." }
        }
        template data-notice="too-long" {
            span { "That note is too long (65536 bytes at most)." }
        }
        template data-notice="no-such" {
            span { "That note is gone." }
        }
        template data-notice="duplicate" {
            span { "That note already exists." }
        }
        template data-notice="generic" {
            span { "That did not work." }
        }
        template data-notice="rejected" {
            span { "The server refused a note, so it was dropped." }
        }
        template data-notice="storage" {
            span { "Storage is unavailable - notes stay in this tab only." }
        }
        template data-notice="paired" {
            span { "Paired as " }
            span data-device="" {}
            span { ". On iPhone: Share, then Add to Home Screen. The app opens already paired." }
        }
        template data-notice="pair-failed" {
            span { "That code did not work. Run dulynoted pair <name> on the computer and type the new code." }
        }
    }
}
