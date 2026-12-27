use gpui::{App, KeyDownEvent};

pub(super) struct Input {
    pub(super) value: String,
    caret: usize,
    limit: usize,
}

impl Input {
    pub(super) fn new(value: &str, limit: usize) -> Self {
        Self {
            value: value.to_owned(),
            caret: value.len(),
            limit,
        }
    }

    pub(super) fn apply(&mut self, event: &KeyDownEvent, clipboard: Option<&str>) -> bool {
        let before = self.value.clone();
        let key = event.keystroke.key.as_str();
        let shortcut = event.keystroke.modifiers.control
            || event.keystroke.modifiers.platform
            || event.keystroke.modifiers.alt
            || event.keystroke.modifiers.function;
        if shortcut {
            self.apply_shortcut(key, clipboard);
        } else {
            self.apply_character(key, event.keystroke.key_char.as_deref());
        }
        before != self.value
    }

    fn apply_shortcut(&mut self, key: &str, clipboard: Option<&str>) {
        match key {
            "a" => {
                self.value.clear();
                self.caret = 0;
            }
            "v" => {
                if let Some(text) = clipboard {
                    self.insert(text);
                }
            }
            _ => {}
        }
    }

    fn apply_character(&mut self, key: &str, text: Option<&str>) {
        match key {
            "left" => self.caret = previous_boundary(&self.value, self.caret),
            "right" => self.caret = next_boundary(&self.value, self.caret),
            "home" => self.caret = 0,
            "end" => self.caret = self.value.len(),
            "backspace" if self.caret > 0 => {
                let start = previous_boundary(&self.value, self.caret);
                self.value.replace_range(start..self.caret, "");
                self.caret = start;
            }
            "delete" if self.caret < self.value.len() => {
                let end = next_boundary(&self.value, self.caret);
                self.value.replace_range(self.caret..end, "");
            }
            _ => {
                if let Some(text) = text {
                    self.insert(text);
                }
            }
        }
    }

    fn insert(&mut self, text: &str) {
        let mut end = text.len().min(self.limit.saturating_sub(self.value.len()));
        while !text.is_char_boundary(end) {
            end -= 1;
        }
        self.value.insert_str(self.caret, &text[..end]);
        self.caret += end;
    }
}

fn previous_boundary(text: &str, caret: usize) -> usize {
    text[..caret]
        .char_indices()
        .next_back()
        .map_or(0, |(index, _)| index)
}

fn next_boundary(text: &str, caret: usize) -> usize {
    caret + text[caret..].chars().next().map_or(0, char::len_utf8)
}

pub(super) fn clipboard_text(event: &KeyDownEvent, app: &App) -> Option<String> {
    let key = event.keystroke.key.as_str();
    let modified = event.keystroke.modifiers.control || event.keystroke.modifiers.platform;
    (modified && key.eq_ignore_ascii_case("v"))
        .then(|| app.read_from_clipboard().and_then(|item| item.text()))
        .flatten()
}

#[cfg(test)]
mod tests {
    use super::Input;

    #[test]
    fn insertion_respects_utf8_and_byte_limits() {
        let mut input = Input::new("x", 5);
        input.insert("🙂🙂");
        assert_eq!(input.value, "x🙂");
        assert_eq!(input.caret, 5);
    }
}
