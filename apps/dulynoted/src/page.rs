//! The page's HTML, written with maud. (Stub: the page unit replaces this file.)
use maud::{DOCTYPE, html};

/// The one document served at `/`: the same for every visitor, with no data in it.
pub fn document() -> String {
    html! {
        (DOCTYPE)
        html lang="en" {
            head {
                meta charset="utf-8";
                title { "dulynoted" }
            }
            body {}
        }
    }
    .into_string()
}
