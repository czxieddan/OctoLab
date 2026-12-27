use crate::model::{DeliverySummary, matches_query};

#[derive(Default)]
pub(super) struct Catalog {
    rows: Vec<DeliverySummary>,
    search: Vec<String>,
    visible: Vec<usize>,
    selected: Option<usize>,
}

impl Catalog {
    pub fn new(rows: Vec<DeliverySummary>) -> Self {
        let search = rows.iter().map(DeliverySummary::search_text).collect();
        Self {
            rows,
            search,
            ..Self::default()
        }
    }

    pub fn filter(&mut self, query: &str, preferred: Option<u64>) {
        let query = query.to_lowercase();
        self.visible.clear();
        self.visible.extend(
            self.search
                .iter()
                .enumerate()
                .filter_map(|(i, text)| matches_query(text, &query).then_some(i)),
        );
        self.selected = self
            .visible
            .iter()
            .copied()
            .find(|&i| Some(self.rows[i].id) == preferred)
            .or_else(|| self.visible.first().copied());
    }

    pub fn len(&self) -> usize {
        self.rows.len()
    }
    pub fn matches(&self) -> usize {
        self.visible.len()
    }

    pub fn row(&self, position: usize) -> &DeliverySummary {
        &self.rows[self.visible[position]]
    }

    pub fn select(&mut self, position: usize) {
        self.selected = self.visible.get(position).copied();
    }

    pub fn position(&self) -> Option<usize> {
        let index = self.selected?;
        self.visible.binary_search(&index).ok()
    }

    pub fn selected(&self) -> Option<&DeliverySummary> {
        Some(&self.rows[self.selected?])
    }

    pub fn id(&self) -> Option<u64> {
        Some(self.selected()?.id)
    }

    pub fn previous(&self) -> Option<u64> {
        let index = self.selected?;
        let event = &self.rows[index].event;
        self.rows[index + 1..]
            .iter()
            .find(|row| &row.event == event)
            .map(|row| row.id)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::sample;
    use serde_json::json;

    #[test]
    fn filtering_preserves_visible_selection_and_compares_against_older_events_only() {
        let mut rows: Vec<_> = (1..=4)
            .rev()
            .map(|id| sample(id, json!({})).summary)
            .collect();
        rows[1].repository = Some("Org/Repo".into());
        rows[2].event = "push".into();
        rows[2].status_code = Some(503);
        let mut catalog = Catalog::new(rows);
        catalog.filter("  ISSUES  200 ", None);
        assert_eq!(catalog.matches(), 3);
        catalog.select(1);
        assert_eq!(catalog.id(), Some(3));
        catalog.filter("org/repo", catalog.id());
        assert_eq!(catalog.previous(), Some(1));
        catalog.filter("failed push", catalog.id());
        assert_eq!(catalog.id(), Some(2));
        assert_eq!(catalog.previous(), None);
        catalog.filter("missing", catalog.id());
        assert!(catalog.selected().is_none());
        catalog.filter("", None);
        assert_eq!(catalog.id(), Some(4));
        catalog.select(3);
        assert_eq!(catalog.previous(), None);
    }
}
