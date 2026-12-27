use anyhow::{Context, Result};
use gpui::SharedString;

use crate::{compare, storage::Store};

const PREVIEW_LIMIT: usize = 1024 * 1024;

#[derive(Copy, Clone, PartialEq, Eq)]
pub(super) enum Panel {
    Payload,
    Headers,
    Response,
    Compare,
    History,
}

impl Panel {
    pub const ALL: [(Self, &'static str); 5] = [
        (Self::Payload, "Payload"),
        (Self::Headers, "Headers"),
        (Self::Response, "Response"),
        (Self::Compare, "Compare"),
        (Self::History, "Replay history"),
    ];

    pub fn label(self) -> &'static str {
        Self::ALL
            .iter()
            .find(|(panel, _)| *panel == self)
            .map_or("delivery", |(_, label)| label)
    }

    pub fn load(self, store: &Store, id: u64, previous: Option<u64>) -> Result<Preview> {
        let text = match self {
            Self::Payload => serde_json::to_string_pretty(store.require(id)?.payload()?)?,
            Self::Headers => serde_json::to_string_pretty(&store.require(id)?.request.headers)?,
            Self::Response => {
                let response = store
                    .require(id)?
                    .response
                    .context("No receiver response was recorded.")?;
                serde_json::to_string_pretty(&response)?
            }
            Self::Compare => {
                let earlier = previous.context("No earlier delivery of this event is saved.")?;
                compare::describe(store, earlier, id)?
            }
            Self::History => {
                let records = store.replay_history_recent(Some(id), 20)?;
                if records.is_empty() {
                    "No replay attempts recorded for this delivery.".into()
                } else {
                    records
                        .iter()
                        .map(|row| row.diagnostic())
                        .collect::<Vec<_>>()
                        .join("\n\n")
                }
            }
        };
        Ok(Preview::new(text))
    }
}

pub(super) struct Preview {
    pub lines: Vec<SharedString>,
}

impl Preview {
    pub fn new(mut text: String) -> Self {
        if text.len() > PREVIEW_LIMIT {
            let mut end = PREVIEW_LIMIT;
            while !text.is_char_boundary(end) {
                end -= 1;
            }
            text.truncate(end);
            text.push_str("\n\n[Preview limited to 1 MiB. Use the CLI for full output.]");
        }
        let lines = text.lines().map(SharedString::from).collect();
        Self { lines }
    }
}

#[cfg(test)]
mod tests {
    use super::{PREVIEW_LIMIT, Preview};

    #[test]
    fn preview_is_bounded_without_splitting_utf8() {
        let preview = Preview::new("🙂".repeat(PREVIEW_LIMIT / 4 + 1));
        let rendered = preview
            .lines
            .iter()
            .map(|line| line.as_ref())
            .collect::<Vec<_>>()
            .join("\n");
        assert!(rendered.len() <= PREVIEW_LIMIT + 64);
        assert!(rendered.contains("Preview limited to 1 MiB"));
    }
}
