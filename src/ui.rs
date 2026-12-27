#![cfg(feature = "desktop")]

mod catalog;
mod input;
mod preview;

use std::sync::Arc;

use anyhow::Context;
use gpui::{
    App, Bounds, Context as ViewContext, Div, FocusHandle, InteractiveElement, KeyDownEvent,
    Render, ScrollStrategy, Stateful, StatefulInteractiveElement, UniformListScrollHandle, Window,
    WindowBounds, WindowOptions, div, prelude::*, px, rgb, size, uniform_list,
};
use gpui_platform::application;
use tokio::runtime::Handle;
use zeroize::Zeroizing;

use crate::{
    credentials, fixture,
    model::{DeliverySummary, ReplayRecord},
    replay,
    storage::Store,
    workflow,
};

use self::{
    catalog::Catalog,
    input::{Input, clipboard_text},
    preview::{Panel, Preview},
};

#[derive(Copy, Clone, PartialEq, Eq)]
enum Operation {
    Sync,
    Export,
    Replay,
}

struct DeliveryView {
    store: Arc<Store>,
    runtime: Handle,
    api: String,
    catalog: Catalog,
    query: Input,
    target: Input,
    search_focus: FocusHandle,
    target_focus: FocusHandle,
    list_scroll: UniformListScrollHandle,
    active_panel: Panel,
    preview: Option<Preview>,
    preview_error: Option<String>,
    generation: u64,
    busy: Option<Operation>,
    status: String,
}

impl DeliveryView {
    fn select(&mut self, position: usize, cx: &mut ViewContext<Self>) {
        self.catalog.select(position);
        self.generation = self.generation.wrapping_add(1);
        self.load_panel(cx);
        self.list_scroll
            .scroll_to_item(position, ScrollStrategy::Nearest);
        cx.notify();
    }

    fn load_panel(&mut self, cx: &mut ViewContext<Self>) {
        let Some(id) = self.catalog.id() else {
            self.preview = None;
            self.preview_error = None;
            return;
        };
        let panel = self.active_panel;
        let previous = self.catalog.previous();
        let generation = self.generation;
        let store = Arc::clone(&self.store);
        let job = self
            .runtime
            .spawn_blocking(move || panel.load(&store, id, previous));
        self.preview = None;
        self.preview_error = None;
        cx.spawn(async move |this, cx| {
            let result = job
                .await
                .context("delivery preview worker stopped")
                .and_then(|result| result);
            let _ = this.update(cx, |this, cx| {
                if this.generation == generation && this.catalog.id() == Some(id) {
                    match result {
                        Ok(preview) => this.preview = Some(preview),
                        Err(error) => this.preview_error = Some(format!("{error:#}")),
                    }
                    cx.notify();
                }
            });
        })
        .detach();
    }

    fn set_panel(&mut self, panel: Panel, cx: &mut ViewContext<Self>) {
        self.active_panel = panel;
        self.generation = self.generation.wrapping_add(1);
        self.load_panel(cx);
        cx.notify();
    }

    fn edit_search(&mut self, event: &KeyDownEvent, cx: &mut ViewContext<Self>) {
        if matches!(event.keystroke.key.as_str(), "down" | "up") {
            if let Some(position) = self.catalog.position() {
                let next = if event.keystroke.key == "down" {
                    position + 1
                } else {
                    position.saturating_sub(1)
                };
                if next < self.catalog.matches() {
                    self.select(next, cx);
                }
            }
            return;
        }
        let clipboard = clipboard_text(event, cx);
        if self.query.apply(event, clipboard.as_deref()) {
            let previous = self.catalog.id();
            self.catalog.filter(&self.query.value, previous);
            if self.catalog.id() != previous {
                self.generation = self.generation.wrapping_add(1);
                self.load_panel(cx);
            }
            if let Some(position) = self.catalog.position() {
                self.list_scroll
                    .scroll_to_item(position, ScrollStrategy::Top);
            }
            cx.notify();
        }
    }

    fn sync(&mut self, cx: &mut ViewContext<Self>) {
        if self.busy.is_some() {
            return;
        }
        self.busy = Some(Operation::Sync);
        self.status = "Syncing GitHub webhook deliveries…".into();
        let store = Arc::clone(&self.store);
        let runtime = self.runtime.clone();
        let api = self.api.clone();
        cx.notify();
        cx.spawn(async move |this, cx| {
            let worker_runtime = runtime.clone();
            let result = runtime
                .spawn_blocking(move || {
                    let count = worker_runtime.block_on(workflow::sync(&store, 100, &api))?;
                    let rows = store.list_summaries()?;
                    Ok::<_, anyhow::Error>((count, rows))
                })
                .await
                .context("GitHub sync worker stopped")
                .and_then(|result| result);
            let _ = this.update(cx, |this, cx| {
                this.busy = None;
                match result {
                    Ok((count, rows)) => {
                        let selected = this.catalog.id();
                        this.catalog = Catalog::new(rows);
                        this.catalog.filter(&this.query.value, selected);
                        this.status = format!("Sync complete · {count} new deliveries captured.");
                        this.generation = this.generation.wrapping_add(1);
                        this.load_panel(cx);
                        if let Some(position) = this.catalog.position() {
                            this.list_scroll
                                .scroll_to_item(position, ScrollStrategy::Top);
                        }
                    }
                    Err(error) => this.status = format!("Sync failed: {error:#}"),
                }
                cx.notify();
            });
        })
        .detach();
    }

    fn export(&mut self, cx: &mut ViewContext<Self>) {
        if self.busy.is_some() {
            return;
        }
        let Some(id) = self.catalog.id() else { return };
        self.busy = Some(Operation::Export);
        self.status = "Choose where to save the redacted fixture…".into();
        let store = Arc::clone(&self.store);
        let runtime = self.runtime.clone();
        let directory = self
            .store
            .path()
            .parent()
            .unwrap_or_else(|| std::path::Path::new("."))
            .to_owned();
        let receiver = cx.prompt_for_new_path(&directory, Some(&format!("fixture-{id}.json")));
        cx.notify();
        cx.spawn(async move |this, cx| {
            let result = match receiver.await {
                Ok(Ok(Some(path))) => {
                    let job = runtime.spawn_blocking(move || {
                        let delivery = store.require(id)?;
                        fixture::export(&delivery, &path, false, true, &[], false)
                            .map(|()| path.display().to_string())
                    });
                    job.await
                        .context("fixture export worker stopped")
                        .and_then(|result| result)
                }
                Ok(Ok(None)) => Ok(String::new()),
                Ok(Err(error)) => Err(error).context("file picker failed"),
                Err(error) => Err(anyhow::anyhow!("file picker closed: {error}")),
            };
            let _ = this.update(cx, |this, cx| {
                this.busy = None;
                this.status = match result {
                    Ok(path) if path.is_empty() => "Fixture export cancelled.".into(),
                    Ok(path) => format!("Fixture saved to {path} · secret-like fields redacted."),
                    Err(error) => format!("Fixture export failed: {error:#}"),
                };
                cx.notify();
            });
        })
        .detach();
    }
    fn replay(&mut self, cx: &mut ViewContext<Self>) {
        if self.busy.is_some() {
            return;
        }
        let Some(id) = self.catalog.id() else { return };
        self.busy = Some(Operation::Replay);
        self.status = format!("Replaying delivery {id} against the local receiver…");
        let store = Arc::clone(&self.store);
        let runtime = self.runtime.clone();
        let target = self.target.value.clone();
        cx.notify();
        cx.spawn(async move |this, cx| {
            let result = replay_attempt(runtime, store, id, target).await;
            let _ = this.update(cx, |this, cx| {
                this.busy = None;
                this.status = result.map_or_else(
                    |error| format!("Replay failed: {error:#}"),
                    |summary| format!("Replay complete · {summary}"),
                );
                if this.active_panel == Panel::History {
                    this.set_panel(Panel::History, cx);
                }
                cx.notify();
            });
        })
        .detach();
    }
}

async fn replay_attempt(
    runtime: Handle,
    store: Arc<Store>,
    id: u64,
    target: String,
) -> anyhow::Result<String> {
    let history_store = Arc::clone(&store);
    let (delivery, secret): (_, Zeroizing<String>) = runtime
        .spawn_blocking(move || {
            let (app_id, secret) = credentials::load_webhook_secret()?;
            store.check_app(&app_id)?;
            Ok::<_, anyhow::Error>((store.require(id)?, secret))
        })
        .await
        .context("credential lookup worker stopped")??;
    let task_target = target.clone();
    let attempts = runtime
        .spawn(
            async move { replay::replay(&delivery, &task_target, &secret, false, 1, false).await },
        )
        .await
        .context("replay task stopped")??;
    let mut lines = Vec::with_capacity(attempts.len());
    for attempt in attempts {
        let row = ReplayRecord::new(id, &target, false, &attempt);
        let summary = row.diagnostic();
        let store = Arc::clone(&history_store);
        runtime
            .spawn_blocking(move || store.record_replay(&row))
            .await
            .context("replay history worker stopped")??;
        lines.push(summary);
    }
    Ok(lines.join(" · "))
}

impl Render for DeliveryView {
    fn render(&mut self, window: &mut Window, cx: &mut ViewContext<Self>) -> impl IntoElement {
        let width = window.viewport_size().width.as_f32();
        let content = if self.catalog.len() == 0 {
            empty_state()
        } else if self.catalog.matches() == 0 {
            no_matches()
        } else {
            delivery_workspace(self, width, cx)
        };
        div()
            .size_full()
            .flex()
            .flex_col()
            .bg(rgb(0x10151d))
            .text_color(rgb(0xe5edf5))
            .child(header(self, width, cx))
            .child(content)
            .child(status_bar(&self.status))
    }
}

fn header(view: &DeliveryView, width: f32, cx: &mut ViewContext<DeliveryView>) -> Div {
    let search_width = if width < 1100. {
        220.
    } else if width < 1320. {
        270.
    } else {
        330.
    };
    div()
        .flex()
        .items_center()
        .gap_3()
        .px_4()
        .py_3()
        .border_b_1()
        .border_color(rgb(0x293544))
        .child(
            div()
                .flex_1()
                .flex_col()
                .gap_1()
                .child(
                    div()
                        .text_xl()
                        .font_weight(gpui::FontWeight::BOLD)
                        .child("OctoLab"),
                )
                .child(
                    div()
                        .text_xs()
                        .text_color(rgb(0x91a0b2))
                        .child(format!("{} saved · local archive", view.catalog.len())),
                ),
        )
        .child(search_box(view, search_width, cx))
        .child(
            action_button("Sync · 100", view.busy.is_some())
                .on_click(cx.listener(|this, _, _, cx| this.sync(cx))),
        )
}

fn search_box(
    view: &DeliveryView,
    width: f32,
    cx: &mut ViewContext<DeliveryView>,
) -> Stateful<Div> {
    div()
        .id("delivery-search")
        .track_focus(&view.search_focus)
        .on_click(cx.listener(|this, _, window, cx| this.search_focus.focus(window, cx)))
        .on_key_down(
            cx.listener(|this, event: &KeyDownEvent, _window, cx| this.edit_search(event, cx)),
        )
        .w(px(width))
        .px_3()
        .py_2()
        .rounded_md()
        .border_1()
        .border_color(rgb(0x293544))
        .bg(rgb(0x0b1016))
        .text_sm()
        .child(input_label(
            &view.query,
            "Filter events, repositories, status…",
        ))
}

fn input_label(input: &Input, placeholder: &str) -> String {
    if input.value.is_empty() {
        placeholder.into()
    } else {
        format!("{}│", input.value)
    }
}

fn empty_state() -> Div {
    div()
        .flex_1()
        .flex()
        .items_center()
        .justify_center()
        .gap_3()
        .child(
            div()
                .text_2xl()
                .font_weight(gpui::FontWeight::SEMIBOLD)
                .child("No deliveries saved yet"),
        )
        .child(
            div()
                .text_sm()
                .text_color(rgb(0x91a0b2))
                .child("Configure a GitHub App, then select Sync to capture webhook deliveries."),
        )
}

fn no_matches() -> Div {
    div()
        .flex_1()
        .flex()
        .items_center()
        .justify_center()
        .text_color(rgb(0x91a0b2))
        .child("No deliveries match this filter. Edit the search field to see more events.")
}

fn delivery_workspace(view: &DeliveryView, width: f32, cx: &mut ViewContext<DeliveryView>) -> Div {
    let list_width = if width < 1100. {
        280.
    } else if width < 1320. {
        340.
    } else {
        420.
    };
    div()
        .flex_1()
        .flex()
        .gap_3()
        .p_3()
        .child(delivery_list(view, list_width, cx))
        .child(delivery_detail(view, cx))
}

fn delivery_list(view: &DeliveryView, width: f32, cx: &mut ViewContext<DeliveryView>) -> Div {
    let count = view.catalog.matches();
    div()
        .w(px(width))
        .flex_shrink_0()
        .overflow_hidden()
        .rounded_lg()
        .border_1()
        .border_color(rgb(0x293544))
        .child(
            uniform_list(
                "delivery-list",
                count,
                cx.processor(|this, range: std::ops::Range<usize>, _, cx| {
                    range
                        .map(|index| {
                            let row = this.catalog.row(index);
                            let active = this.catalog.position() == Some(index);
                            delivery_row(row, active)
                                .id(row.id)
                                .on_click(cx.listener(move |this, _, _, cx| this.select(index, cx)))
                        })
                        .collect::<Vec<_>>()
                }),
            )
            .track_scroll(&view.list_scroll)
            .size_full(),
        )
}

fn delivery_row(row: &DeliverySummary, active: bool) -> Div {
    let repository = row.repository.as_deref().unwrap_or("unknown repository");
    let action = row.action.as_deref().unwrap_or("-");
    let color = if row.successful() {
        rgb(0x62d6a5)
    } else {
        rgb(0xffba69)
    };
    div()
        .w_full()
        .flex()
        .items_center()
        .gap_2()
        .px_3()
        .py_2()
        .border_b_1()
        .border_color(rgb(0x25313e))
        .bg(if active { rgb(0x1b2a3a) } else { rgb(0x10151d) })
        .cursor_pointer()
        .child(
            div()
                .w(px(150.))
                .flex()
                .flex_col()
                .gap_1()
                .child(
                    div()
                        .text_color(rgb(0x8db8ff))
                        .font_weight(gpui::FontWeight::SEMIBOLD)
                        .child(row.event.clone()),
                )
                .child(
                    div()
                        .text_xs()
                        .text_color(rgb(0x91a0b2))
                        .truncate()
                        .child(format!("{repository} · #{}", row.id)),
                ),
        )
        .child(div().flex_1().text_sm().truncate().child(action.to_owned()))
        .child(
            div()
                .text_xs()
                .text_color(color)
                .child(row.status_code.map_or("—".into(), |code| code.to_string())),
        )
}

fn delivery_detail(view: &DeliveryView, cx: &mut ViewContext<DeliveryView>) -> Div {
    let Some(summary) = view.catalog.selected() else {
        return detail_message("Select a delivery to inspect its request and receiver response.");
    };
    div()
        .flex_1()
        .flex()
        .flex_col()
        .gap_2()
        .p_4()
        .rounded_lg()
        .border_1()
        .border_color(rgb(0x293544))
        .child(delivery_heading(summary))
        .child(delivery_result(summary))
        .child(action_row(view, cx))
        .child(panel_tabs(view, cx))
        .child(preview_panel(view, cx))
        .child(div().text_xs().text_color(rgb(0x66758a)).child(format!(
            "{} · GUID {} · installation {:?}",
            summary.delivered_at, summary.guid, summary.installation_id
        )))
}

fn delivery_heading(row: &DeliverySummary) -> Div {
    div()
        .flex()
        .items_center()
        .justify_between()
        .child(
            div()
                .flex()
                .flex_col()
                .gap_1()
                .child(
                    div()
                        .text_xl()
                        .font_weight(gpui::FontWeight::SEMIBOLD)
                        .child(row.event.clone()),
                )
                .child(div().text_sm().text_color(rgb(0x91a0b2)).child(format!(
                    "{} · {}",
                    row.action.as_deref().unwrap_or("-"),
                    row.delivered_at
                ))),
        )
        .child(
            div()
                .px_3()
                .py_2()
                .rounded_md()
                .bg(rgb(0x1b2734))
                .text_sm()
                .child(format!("Delivery #{}", row.id)),
        )
}

fn delivery_result(row: &DeliverySummary) -> Div {
    let code = row
        .status_code
        .map_or("no HTTP status".into(), |code| format!("HTTP {code}"));
    let duration = row.duration.map_or("unknown duration".into(), |seconds| {
        format!("{seconds:.3}s")
    });
    div().text_sm().text_color(rgb(0x91a0b2)).child(format!(
        "{code} · {} · {duration}",
        row.status.as_deref().unwrap_or("unknown result")
    ))
}

fn action_row(view: &DeliveryView, cx: &mut ViewContext<DeliveryView>) -> Div {
    let disabled = view.busy.is_some();
    div()
        .flex()
        .flex_col()
        .gap_2()
        .child(
            div()
                .flex()
                .gap_2()
                .child(
                    action_button("Export fixture", disabled)
                        .on_click(cx.listener(|this, _, _, cx| this.export(cx))),
                )
                .child(
                    action_button("Replay locally", disabled)
                        .on_click(cx.listener(|this, _, _, cx| this.replay(cx))),
                ),
        )
        .child(target_box(view, cx))
}

fn target_box(view: &DeliveryView, cx: &mut ViewContext<DeliveryView>) -> Stateful<Div> {
    div()
        .id("replay-target")
        .track_focus(&view.target_focus)
        .on_click(cx.listener(|this, _, window, cx| this.target_focus.focus(window, cx)))
        .on_key_down(cx.listener(|this, event: &KeyDownEvent, _window, cx| {
            let clipboard = clipboard_text(event, cx);
            if this.target.apply(event, clipboard.as_deref()) {
                cx.notify();
            }
        }))
        .w_full()
        .px_2()
        .py_2()
        .rounded_md()
        .border_1()
        .border_color(rgb(0x293544))
        .bg(rgb(0x0b1016))
        .text_xs()
        .child(input_label(&view.target, "Local webhook URL"))
}

fn panel_tabs(view: &DeliveryView, cx: &mut ViewContext<DeliveryView>) -> Div {
    div()
        .flex()
        .gap_2()
        .children(Panel::ALL.into_iter().map(|(panel, label)| {
            let active = panel == view.active_panel;
            action_button(label, false)
                .bg(if active { rgb(0x25405c) } else { rgb(0x1b2734) })
                .on_click(cx.listener(move |this, _, _, cx| this.set_panel(panel, cx)))
        }))
}
fn preview_panel(view: &DeliveryView, cx: &mut ViewContext<DeliveryView>) -> Div {
    if let Some(error) = &view.preview_error {
        return detail_message(&format!(
            "Could not load {}: {error}",
            view.active_panel.label()
        ));
    }
    let Some(preview) = &view.preview else {
        return detail_message("Loading selected delivery from the local archive…");
    };
    let lines = preview.lines.clone();
    let count = lines.len();
    div()
        .flex_1()
        .min_h(px(100.))
        .overflow_hidden()
        .rounded_md()
        .bg(rgb(0x0b1016))
        .p_2()
        .child(
            uniform_list(
                "preview-lines",
                count,
                cx.processor(move |_, range: std::ops::Range<usize>, _, _| {
                    range
                        .map(|index| {
                            div()
                                .id(index)
                                .h(px(20.))
                                .w_full()
                                .truncate()
                                .text_sm()
                                .child(lines[index].clone())
                        })
                        .collect::<Vec<_>>()
                }),
            )
            .size_full(),
        )
}

fn detail_message(message: &str) -> Div {
    div()
        .flex_1()
        .flex()
        .items_center()
        .justify_center()
        .px_4()
        .text_color(rgb(0x91a0b2))
        .child(message.to_owned())
}

fn action_button(label: &'static str, disabled: bool) -> Stateful<Div> {
    div()
        .id(label)
        .px_3()
        .py_2()
        .rounded_md()
        .bg(if disabled {
            rgb(0x121a23)
        } else {
            rgb(0x1b2734)
        })
        .text_sm()
        .text_color(if disabled {
            rgb(0x66758a)
        } else {
            rgb(0xe5edf5)
        })
        .when(!disabled, |button| button.cursor_pointer())
        .child(label)
}

fn status_bar(status: &str) -> Div {
    div()
        .flex()
        .px_4()
        .py_2()
        .border_t_1()
        .border_color(rgb(0x293544))
        .child(
            div()
                .text_sm()
                .text_color(rgb(0x91a0b2))
                .truncate()
                .child(status.to_owned()),
        )
}

pub fn run(store: Arc<Store>, deliveries: Vec<DeliverySummary>, api: String, runtime: Handle) {
    application().run(move |cx: &mut App| {
        let mut catalog = Catalog::new(deliveries);
        catalog.filter("", None);
        let initial_id = catalog.id();
        let display = cx
            .primary_display()
            .map(|display| display.visible_bounds().size)
            .unwrap_or(size(px(1440.), px(900.)));
        let bounds = Bounds::centered(
            None,
            size(px(1440.).min(display.width), px(900.).min(display.height)),
            cx,
        );
        cx.on_window_closed(|cx, _| {
            if cx.windows().is_empty() {
                cx.quit();
            }
        })
        .detach();
        cx.open_window(
            WindowOptions {
                window_bounds: Some(WindowBounds::Windowed(bounds)),
                window_min_size: Some(size(
                    px(900.).min(display.width),
                    px(620.).min(display.height),
                )),
                titlebar: Some(gpui::TitlebarOptions {
                    title: Some("OctoLab".into()),
                    ..Default::default()
                }),
                ..Default::default()
            },
            move |window, cx| {
                let search_focus = cx.focus_handle();
                search_focus.focus(window, cx);
                let target_focus = cx.focus_handle();
                let view = cx.new(|_| DeliveryView {
                    store: Arc::clone(&store),
                    runtime: runtime.clone(),
                    api,
                    catalog,
                    query: Input::new("", 256),
                    target: Input::new("http://127.0.0.1:3000/webhooks/github", 2048),
                    search_focus,
                    target_focus,
                    list_scroll: UniformListScrollHandle::default(),
                    active_panel: Panel::Payload,
                    preview: None,
                    preview_error: None,
                    generation: 0,
                    busy: None,
                    status: "Choose a delivery or sync new webhook events.".into(),
                });
                if initial_id.is_some() {
                    view.update(cx, |view, cx| view.load_panel(cx));
                }
                view
            },
        )
        .detach_and_log_err(cx);
        cx.activate(true);
    });
}
