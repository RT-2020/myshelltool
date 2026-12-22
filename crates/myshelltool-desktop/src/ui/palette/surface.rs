use gpui_kit::component::{
    Sizable,
    button::ButtonVariants,
    command::{Command as KitCommand, CommandItem, CommandState},
};
use gpui_kit::{
    AppContext, Context, Entity, FocusHandle, InteractiveElement, IntoElement, ParentElement,
    Render, Role, StatefulInteractiveElement, Styled, WeakEntity, Window, div,
    prelude::FluentBuilder, px,
};
use myshelltool_desktop::{
    terminal::TerminalAction,
    theme::{MONO_FONT, WorkspaceTheme, pointer_button},
};

use super::{COMMANDS, Command, Mode, Row, Workbench};

pub(super) struct PaletteView {
    owner: WeakEntity<Workbench>,
    mode: Mode,
    pub(super) commands: Entity<CommandState>,
    pub(super) focus_scope: FocusHandle,
    pub(super) close_focus: FocusHandle,
    query: String,
    rows: Vec<Row>,
}

impl PaletteView {
    pub(super) fn new(
        owner: WeakEntity<Workbench>,
        mode: Mode,
        rows: Vec<Row>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        Self {
            owner,
            mode,
            commands: cx.new(|cx| CommandState::new(window, cx)),
            focus_scope: cx.focus_handle(),
            close_focus: cx.focus_handle(),
            query: String::new(),
            rows,
        }
    }

    pub(super) fn cancel(&self, window: &mut Window, cx: &mut Context<Self>) {
        let source = cx.entity();
        let _ = self
            .owner
            .update(cx, |owner, cx| owner.close_palette(&source, window, cx));
    }

    fn set_query(&mut self, query: &str, cx: &mut Context<Self>) {
        if self.commands.read(cx).query(cx).as_ref() != query {
            return;
        }
        if let Some(owner) = self.owner.upgrade() {
            self.query = query.to_owned();
            self.rows = owner.read(cx).palette_rows(self.mode, query, cx);
            cx.notify();
        }
    }

    fn choose(
        &mut self,
        index: usize,
        rendered_query: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        // Command confirmation is deferred. Never use rows from an earlier query.
        if index >= self.rows.len()
            || rendered_query != self.query
            || self.commands.read(cx).query(cx).as_ref() != rendered_query
        {
            return;
        }
        let item = self.rows.remove(index).item;
        let source = cx.entity();
        let _ = self.owner.update(cx, |owner, cx| {
            if owner.close_palette(&source, window, cx) {
                owner.apply_palette_item(item, window, cx);
            }
        });
    }
}

impl Render for PaletteView {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = WorkspaceTheme::read(cx);
        let close = pointer_button("palette-close")
            .track_focus(&self.close_focus)
            .small()
            .ghost()
            .label("关闭")
            .on_click(cx.listener(|view, _, window, cx| view.cancel(window, cx)));
        div()
            .id("workbench-palette")
            .track_focus(&self.focus_scope)
            .flex()
            .flex_col()
            .gap(px(8.))
            .child(
                div()
                    .flex()
                    .items_center()
                    .justify_between()
                    .child(div().text_color(theme.muted).child(match self.mode {
                        Mode::Search => "查找当前窗口中的连接、会话和文件",
                        Mode::Commands => "选择会话或执行已列出的操作",
                        Mode::Shortcuts => "终端、会话与工作台",
                    }))
                    .child(close),
            )
            .when(self.mode == Mode::Shortcuts, |panel| {
                panel.child(cheatsheet(theme))
            })
            .when(self.mode != Mode::Shortcuts, |panel| {
                let on_query = cx.weak_entity();
                let on_confirm = on_query.clone();
                let rendered_query = self.query.clone();
                let commands = KitCommand::new(&self.commands)
                    .filterable(false)
                    .bordered(false)
                    .placeholder(if self.mode == Mode::Commands {
                        "搜索会话或动作…"
                    } else {
                        "搜索连接、会话或已加载文件…"
                    })
                    .aria_label(self.mode.title())
                    .empty(|_, _, _| {
                        div()
                            .id("palette-empty")
                            .role(Role::Status)
                            .child("没有匹配项")
                    })
                    .items(self.rows.iter().map(|row| {
                        let label = row.label.clone();
                        let detail = row.detail.clone();
                        CommandItem::new().label(label.clone()).child(move |_, _| {
                            div()
                                .cursor_pointer()
                                .flex()
                                .justify_between()
                                .items_center()
                                .gap_2()
                                .w_full()
                                .child(div().min_w_0().flex_1().truncate().child(label.clone()))
                                .child(
                                    div()
                                        .flex_shrink_0()
                                        .font_family(MONO_FONT)
                                        .text_size(px(11.))
                                        .text_color(theme.muted)
                                        .child(detail.clone()),
                                )
                        })
                    }))
                    .on_query(move |query, _, cx| {
                        let _ = on_query.update(cx, |view, cx| view.set_query(query, cx));
                    })
                    .on_confirm(move |index, window, cx| {
                        let _ = on_confirm.update(cx, |view, cx| {
                            view.choose(index.row, &rendered_query, window, cx)
                        });
                    });
                panel.child(commands).child(
                    div()
                        .text_size(px(12.))
                        .text_color(theme.muted)
                        .child("↑ ↓ 选择　Enter 确认　Esc 返回"),
                )
            })
    }
}

fn cheatsheet(theme: WorkspaceTheme) -> impl IntoElement {
    let shortcut = |action| {
        let entry = COMMANDS
            .iter()
            .find(|entry| entry.action == action)
            .expect("shortcut sheet uses registered commands");
        (entry.keys, entry.title)
    };
    let groups = [
        (
            "会话",
            vec![
                shortcut(Command::Connect),
                ("Ctrl+Tab", "切换到下一个会话"),
                ("Ctrl+Shift+Tab", "切换到上一个会话"),
                ("Ctrl+W", "关闭当前会话"),
                ("Ctrl+K", "全局搜索"),
            ],
        ),
        (
            "编辑",
            vec![
                shortcut(Command::Terminal(TerminalAction::Copy)),
                ("Ctrl+Shift+V", "粘贴，危险内容需确认"),
                shortcut(Command::Terminal(TerminalAction::Find)),
                ("Ctrl+Shift+F", "在替换屏中打开应用查找"),
                shortcut(Command::Terminal(TerminalAction::Clear)),
            ],
        ),
        (
            "字体",
            vec![
                shortcut(Command::GrowFont),
                shortcut(Command::ShrinkFont),
                shortcut(Command::ResetFont),
                ("Ctrl+滚轮", "缩放终端字号"),
            ],
        ),
        (
            "视图",
            vec![
                ("Ctrl+Shift+P", "命令面板"),
                (
                    shortcut(Command::Shortcuts).0,
                    "在终端和文本输入框外打开本速查表",
                ),
                ("Ctrl+Shift+N", "新建工作台窗口"),
                ("Ctrl+Alt+M", "将当前会话移到新窗口"),
                ("Ctrl+Alt+← / →", "移动当前会话标签"),
                ("Esc", "关闭当前浮层"),
            ],
        ),
    ];
    div()
        .id("shortcut-cheatsheet")
        .max_h(px(400.))
        .overflow_y_scroll()
        .flex()
        .flex_wrap()
        .gap_2()
        .children(groups.into_iter().map(|(title, shortcuts)| {
            div()
                .flex_1()
                .min_w(px(248.))
                .flex()
                .flex_col()
                .gap_2()
                .p_2()
                .rounded_sm()
                .border_1()
                .border_color(theme.border)
                .bg(theme.panel_alt)
                .child(div().text_color(theme.accent).child(title))
                .children(shortcuts.into_iter().map(|(keys, label)| {
                    div()
                        .flex()
                        .flex_wrap()
                        .gap_2()
                        .child(
                            div()
                                .font_family(MONO_FONT)
                                .text_color(theme.text)
                                .child(keys),
                        )
                        .child(div().text_color(theme.muted).child(label))
                }))
        }))
}
