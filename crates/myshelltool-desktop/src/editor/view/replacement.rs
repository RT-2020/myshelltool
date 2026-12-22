use std::{sync::Arc, time::Duration};

use gpui_kit::component::{
    Selectable, Sizable,
    button::ButtonVariants,
    input::{
        Input, InputEvent, InputState, RangeDecoration, RangeDecorationCollection,
        RangeDecorationStyle, Rope, RopeExt,
    },
};
use gpui_kit::{
    AppContext, Context, Entity, InteractiveElement, IntoElement, ParentElement, Role,
    StatefulInteractiveElement, Styled, Subscription, Task, Window, div, prelude::FluentBuilder,
    px,
};

use crate::{
    editor::search::{Matches, Options, Plan, Search, SearchError},
    files::FILE_EDITOR_LIMIT,
    theme::{ButtonCursorExt, WorkspaceTheme, pointer_button},
};

use super::EditorView;

const SYNC_BYTES: usize = 48 * 1024;
const MAX_PAINTED_MATCHES: usize = 512;

struct Scan {
    engine: Search,
    matches: Matches,
    source: Rope,
}

struct ApprovedPreview {
    source: Rope,
    plan: Plan,
}

pub(super) struct Replacement {
    pub open: bool,
    replace: bool,
    find: Entity<InputState>,
    value: Entity<InputState>,
    options: Options,
    generation: u64,
    selected: usize,
    result: Result<Option<Arc<Scan>>, SearchError>,
    preview: Option<ApprovedPreview>,
    work: Option<Task<()>>,
    highlights: RangeDecorationCollection,
    _subscriptions: [Subscription; 2],
}

impl Replacement {
    pub(super) fn new(
        engine: &Entity<gpui_kit::component::input::EditorState>,
        window: &mut Window,
        cx: &mut Context<EditorView>,
    ) -> Self {
        let find = cx.new(|cx| InputState::new(window, cx).placeholder("查找文字"));
        let value = cx.new(|cx| InputState::new(window, cx).placeholder("替换为"));
        let read_find = cx.subscribe_in(&find, window, |view, _, event, _, cx| match event {
            InputEvent::Change => view.update_replace_query(cx),
            InputEvent::PressEnter { shift, .. } => view.move_replace_match(*shift, cx),
            _ => {}
        });
        let read_value =
            cx.subscribe_in(&value, window, |view, _, event, window, cx| match event {
                InputEvent::Change => {
                    view.replacement.preview = None;
                    cx.notify();
                }
                InputEvent::PressEnter { .. } => view.request_replacement(false, false, window, cx),
                _ => {}
            });
        Self {
            open: false,
            replace: false,
            find,
            value,
            options: Options::default(),
            generation: 0,
            selected: 0,
            result: Ok(None),
            preview: None,
            work: None,
            highlights: engine.update(cx, |engine, cx| {
                engine.create_range_decorations_collection(Vec::new(), cx)
            }),
            _subscriptions: [read_find, read_value],
        }
    }
}

impl EditorView {
    pub(super) fn show_document_search(
        &mut self,
        replace: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.loaded.is_none() || self.busy || replace && !self.can_edit_body() {
            return;
        }
        self.replacement.open = true;
        self.replacement.replace = replace;
        self.engine.update(cx, |engine, cx| engine.close_search(cx));
        self.replacement.find.update(cx, |input, cx| {
            input.focus(window, cx);
            input.select_all(window, cx);
        });
        self.update_replace_query(cx);
        cx.notify();
    }

    pub(super) fn reset_document_search(&mut self, cx: &mut Context<Self>) {
        self.replacement.open = false;
        self.replacement.generation = self.replacement.generation.wrapping_add(1);
        self.replacement.result = Ok(None);
        self.replacement.preview = None;
        self.replacement.work = None;
        self.replacement.highlights.clear(cx);
    }

    pub(super) fn hide_replace(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.reset_document_search(cx);
        self.engine
            .update(cx, |engine, cx| engine.focus(window, cx));
        cx.notify();
    }

    pub(super) fn update_replace_query(&mut self, cx: &mut Context<Self>) {
        if !self.replacement.open {
            return;
        }
        self.replacement.generation = self.replacement.generation.wrapping_add(1);
        let generation = self.replacement.generation;
        self.replacement.preview = None;
        self.replacement.work = None;
        self.replacement.selected = 0;
        self.replacement.result = Ok(None);
        self.replacement.highlights.clear(cx);
        let editor = self.engine.read(cx);
        let source = editor.text().clone();
        let cursor = editor.cursor();
        let query = self.replacement.find.read(cx).value();
        let options = self.replacement.options;
        if query.is_empty() {
            cx.notify();
            return;
        }
        if source.len() > FILE_EDITOR_LIMIT {
            self.finish_scan(Err(SearchError::DocumentLimit), cursor, cx);
        } else if options.regex || source.len() > SYNC_BYTES {
            let executor = cx.background_executor().clone();
            self.replacement.work = Some(cx.spawn(async move |view, cx| {
                executor.timer(Duration::from_millis(100)).await;
                let result = executor
                    .spawn(async move { scan(query.as_ref(), options, source) })
                    .await;
                let _ = view.update(cx, |view, cx| {
                    if view.replacement.generation == generation && view.replacement.open {
                        view.finish_scan(result, cursor, cx);
                    }
                });
            }));
            cx.notify();
        } else {
            self.finish_scan(scan(query.as_ref(), options, source), cursor, cx);
        }
    }

    fn finish_scan(
        &mut self,
        result: Result<Option<Scan>, SearchError>,
        cursor: usize,
        cx: &mut Context<Self>,
    ) {
        self.replacement.work = None;
        self.replacement.result = result.map(|value| value.map(Arc::new));
        if let Ok(Some(scan)) = &self.replacement.result {
            let index = scan
                .matches
                .ranges
                .partition_point(|range| range.start < cursor);
            self.replacement.selected = if index == scan.matches.ranges.len() {
                0
            } else {
                index
            };
        }
        self.paint_matches(cx);
        cx.notify();
    }

    fn paint_matches(&self, cx: &mut Context<Self>) {
        let Ok(Some(scan)) = &self.replacement.result else {
            return;
        };
        let theme = WorkspaceTheme::read(cx);
        let selected = self.replacement.selected;
        let start = selected.saturating_sub(MAX_PAINTED_MATCHES / 2);
        let marks = scan
            .matches
            .ranges
            .iter()
            .enumerate()
            .skip(start)
            .take(MAX_PAINTED_MATCHES)
            .map(|(index, range)| {
                RangeDecoration::new(range.clone())
                    .with_style(RangeDecorationStyle::Fill)
                    .with_color(if index == selected {
                        theme.warn.opacity(0.45)
                    } else {
                        theme.accent.opacity(0.18)
                    })
            })
            .collect();
        self.replacement.highlights.set(marks, cx);
    }

    fn move_replace_match(&mut self, previous: bool, cx: &mut Context<Self>) {
        let Ok(Some(scan)) = &self.replacement.result else {
            return;
        };
        let count = scan.matches.ranges.len();
        if count == 0 {
            return;
        }
        let selected = self.replacement.selected;
        let next = if previous {
            (selected + count - 1) % count
        } else {
            (selected + 1) % count
        };
        self.replacement.selected = next;
        let range = scan.matches.ranges[next].clone();
        self.engine.update(cx, |engine, cx| {
            let position = engine.text().offset_to_position(range.start);
            engine.unfold_at(position, cx);
            engine.set_selected_range(range, cx);
        });
        self.paint_matches(cx);
        self.replacement.preview = None;
        cx.notify();
    }

    fn request_replacement(
        &mut self,
        all: bool,
        preview: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if !self.replacement.open
            || !self.replacement.replace
            || self.replacement.work.is_some()
            || !self.can_edit_body()
        {
            return;
        }
        let Ok(Some(scan)) = &self.replacement.result else {
            return;
        };
        let scan = scan.clone();
        let template = self.replacement.value.read(cx).value();
        let index = (!all).then_some(self.replacement.selected);
        let preview = preview || self.replacement.options.regex;
        let generation = self.replacement.generation;
        if self.replacement.options.regex || scan.source.len() > SYNC_BYTES {
            let executor = cx.background_executor().clone();
            let checked_template = template.clone();
            self.replacement.work = Some(cx.spawn_in(window, async move |view, cx| {
                let (source, result) = executor
                    .spawn(async move {
                        let result = scan.engine.plan(
                            &scan.source.to_string(),
                            &scan.matches,
                            index,
                            &template,
                        );
                        (scan.source.clone(), result)
                    })
                    .await;
                let _ = view.update_in(cx, |view, window, cx| {
                    if view.replacement.generation == generation && view.replacement.open {
                        view.replacement.work = None;
                        if view.replacement.value.read(cx).value() == checked_template {
                            view.receive_replacement(source, result, preview, window, cx);
                        }
                        cx.notify();
                    }
                });
            }));
            cx.notify();
        } else {
            let result =
                scan.engine
                    .plan(&scan.source.to_string(), &scan.matches, index, &template);
            self.receive_replacement(scan.source.clone(), result, preview, window, cx);
        }
    }

    fn receive_replacement(
        &mut self,
        source: Rope,
        result: Result<Option<Plan>, SearchError>,
        preview: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        match result {
            Ok(Some(plan)) if preview => {
                self.replacement.preview = Some(ApprovedPreview { source, plan });
                cx.notify();
            }
            Ok(Some(plan)) => self.commit_replacement(ApprovedPreview { source, plan }, window, cx),
            Ok(None) => {}
            Err(error) => self.message(error.message(), true, cx),
        }
    }

    fn apply_replacement_preview(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(approved) = self.replacement.preview.take() {
            self.commit_replacement(approved, window, cx);
        }
    }

    fn commit_replacement(
        &mut self,
        approved: ApprovedPreview,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if !self.can_edit_body() || self.engine.read(cx).text() != &approved.source {
            self.message(SearchError::Stale.message(), true, cx);
            return;
        }
        if !approved.source.bytes().eq(approved.plan.text.bytes()) {
            self.engine.update(cx, |engine, cx| {
                engine.replace_all(approved.plan.text, window, cx)
            });
            self.recheck_dirty(cx);
            self.queue_preview(cx);
            self.update_replace_query(cx);
        }
        cx.notify();
    }

    pub(super) fn replacement_tools(
        &self,
        theme: WorkspaceTheme,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        let state = &self.replacement;
        let count = state
            .result
            .as_ref()
            .ok()
            .and_then(Option::as_ref)
            .map_or(0, |scan| scan.matches.ranges.len());
        let count_status = match &state.result {
            Err(error) => error.message().into(),
            Ok(_) if state.work.is_some() => "正在处理查找…".into(),
            Ok(Some(scan)) if count > 0 => {
                let limit = if scan.matches.truncated { "+" } else { "" };
                let empty = if scan.matches.skipped_empty {
                    " · 已忽略零宽"
                } else {
                    ""
                };
                format!("{}/{count}{limit}{empty}", state.selected + 1)
            }
            Ok(Some(scan)) if scan.matches.skipped_empty => "仅有零宽匹配，已忽略".into(),
            _ => "未匹配".into(),
        };
        let can_replace = count > 0 && self.can_edit_body() && state.work.is_none();
        let can_replace_all = can_replace
            && state
                .result
                .as_ref()
                .ok()
                .and_then(Option::as_ref)
                .is_some_and(|scan| !scan.matches.truncated);
        let options = state.options;
        div()
            .flex()
            .flex_col()
            .gap_2()
            .p_2()
            .rounded_sm()
            .bg(theme.panel_alt)
            .child(
                div()
                    .flex()
                    .flex_wrap()
                    .gap_2()
                    .items_center()
                    .child(
                        div()
                            .flex_1()
                            .min_w(px(104.))
                            .child(Input::new(&state.find).small().aria_label("查找文字")),
                    )
                    .when(state.replace, |row| {
                        row.child(
                            div()
                                .flex_1()
                                .min_w(px(104.))
                                .child(Input::new(&state.value).small().aria_label("替换为")),
                        )
                    })
                    .child(
                        div()
                            .id("editor-search-status")
                            .role(Role::Status)
                            .aria_label(count_status.clone())
                            .text_sm()
                            .text_color(theme.muted)
                            .child(count_status),
                    )
                    .children(
                        [
                            ("editor-replace-case", "大小写", options.case_sensitive),
                            ("editor-replace-word", "全字", options.whole_word),
                            ("editor-search-regex", "正则", options.regex),
                        ]
                        .into_iter()
                        .enumerate()
                        .map(|(index, (id, label, selected))| {
                            pointer_button(id)
                                .small()
                                .outline()
                                .label(label)
                                .selected(selected)
                                .on_click(cx.listener(move |view, _, _, cx| {
                                    let options = &mut view.replacement.options;
                                    match index {
                                        0 => options.case_sensitive = !selected,
                                        1 => options.whole_word = !selected,
                                        _ => options.regex = !selected,
                                    }
                                    view.update_replace_query(cx);
                                }))
                        }),
                    )
                    .children(
                        [
                            ("editor-replace-previous", "上一个", true),
                            ("editor-replace-next", "下一个", false),
                        ]
                        .into_iter()
                        .map(|(id, label, previous)| {
                            pointer_button(id)
                                .small()
                                .ghost()
                                .label(label)
                                .disabled_with_cursor(count == 0)
                                .on_click(cx.listener(move |view, _, _, cx| {
                                    view.move_replace_match(previous, cx)
                                }))
                        }),
                    )
                    .when(state.replace, |row| {
                        row.children(
                            [
                                ("editor-replace-one", "替换当前", false, false, can_replace),
                                (
                                    "editor-replace-all",
                                    "全部替换",
                                    true,
                                    false,
                                    can_replace_all,
                                ),
                                (
                                    "editor-replace-preview",
                                    "预览替换",
                                    true,
                                    true,
                                    can_replace_all,
                                ),
                            ]
                            .into_iter()
                            .map(
                                |(id, label, all, preview, enabled)| {
                                    pointer_button(id)
                                        .small()
                                        .outline()
                                        .label(label)
                                        .disabled_with_cursor(!enabled)
                                        .on_click(cx.listener(move |view, _, window, cx| {
                                            view.request_replacement(all, preview, window, cx)
                                        }))
                                },
                            ),
                        )
                    })
                    .child(
                        pointer_button("editor-replace-close")
                            .small()
                            .ghost()
                            .label(if state.replace {
                                "关闭替换"
                            } else {
                                "关闭查找"
                            })
                            .on_click(
                                cx.listener(|view, _, window, cx| view.hide_replace(window, cx)),
                            ),
                    ),
            )
            .when(state.replace && options.regex, |panel| {
                panel.child(
                    div()
                        .text_sm()
                        .text_color(theme.muted)
                        .child("捕获组 $1、${name}，原匹配 $&，美元符号 $$"),
                )
            })
    }

    pub(super) fn replacement_preview(
        &self,
        theme: WorkspaceTheme,
        cx: &mut Context<Self>,
    ) -> Option<impl IntoElement> {
        self.replacement.preview.as_ref().map(|preview| {
            let summary = format!("替换预览 · {} 处", preview.plan.count);
            div()
                .id("editor-replace-summary")
                .role(Role::Status)
                .aria_label(summary.clone())
                .flex_shrink_0()
                .flex()
                .flex_col()
                .gap_1()
                .p_2()
                .bg(theme.panel_alt)
                .rounded_sm()
                .child(summary)
                .children(preview.plan.examples.iter().map(|(before, after)| {
                    div()
                        .truncate()
                        .text_color(theme.muted)
                        .child(format!("{before} → {after}"))
                }))
                .child(
                    div()
                        .flex()
                        .gap_2()
                        .child(
                            pointer_button("editor-replace-apply")
                                .small()
                                .primary()
                                .label("应用替换")
                                .on_click(cx.listener(|view, _, window, cx| {
                                    view.apply_replacement_preview(window, cx)
                                })),
                        )
                        .child(
                            pointer_button("editor-replace-cancel")
                                .small()
                                .ghost()
                                .label("取消预览")
                                .on_click(cx.listener(|view, _, _, cx| {
                                    view.replacement.preview = None;
                                    cx.notify();
                                })),
                        ),
                )
        })
    }
}

fn scan(query: &str, options: Options, source: Rope) -> Result<Option<Scan>, SearchError> {
    let Some(engine) = Search::new(query, options)? else {
        return Ok(None);
    };
    let matches = engine.find(&source.to_string())?;
    Ok(Some(Scan {
        engine,
        matches,
        source,
    }))
}
