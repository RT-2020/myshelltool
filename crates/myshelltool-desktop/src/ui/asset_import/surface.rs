use gpui_kit::assets::IconName;
use gpui_kit::base::{Dialog, DialogBackdrop, DialogPopup};
use gpui_kit::component::input::{Input, InputState};
use gpui_kit::prelude::FluentBuilder;
use gpui_kit::{
    AnyElement, Context, Entity, FontWeight, InteractiveElement, IntoElement, ParentElement, Role,
    StatefulInteractiveElement, Styled, Window, div, px,
};
use myshelltool_core::asset_import::ImportIndex;
use myshelltool_desktop::theme::{ButtonCursorExt, MONO_FONT, WorkspaceTheme};

use super::{PAGE_ROWS, Preview, Target, Workbench, validate_metadata};
use crate::ui::controls::{
    DIALOG_ACTION_HEIGHT, IMPORT_DIALOG_WIDTH, TEXT_SMALL, dialog_footer, dialog_header,
    dialog_size, icon_button, primary, secondary,
};

impl Workbench {
    pub(in crate::ui) fn render_asset_import(
        &self,
        window: &Window,
        cx: &mut Context<Self>,
    ) -> Option<AnyElement> {
        let import = &self.asset_import;
        let preview = import.preview.as_ref()?;
        let theme = WorkspaceTheme::read(cx);
        let weak = cx.weak_entity();
        let size = dialog_size(window.viewport_size(), IMPORT_DIALOG_WIDTH);
        let mut can_commit = false;
        let content = match (preview, &import.receipt, import.editing) {
            (_, Some(receipt), _) => div()
                .child(format!(
                    "已导入 {} 项连接和 {} 个分组。",
                    receipt.applied.assets.len() - receipt.previous.assets.len(),
                    receipt.applied.groups.len() - receipt.previous.groups.len(),
                ))
                .child("连接前请关闭预览并编辑资产，重新配置本机凭据或私钥，按提示核对主机指纹。")
                .into_any_element(),
            (Ok(preview), None, Some(index)) => {
                let row = preview.rows.get(index)?;
                div()
                    .flex()
                    .flex_col()
                    .gap_2()
                    .child(format!(
                        "第 {} 项 · {}",
                        index + 1,
                        Target::from_asset(&row.asset).title()
                    ))
                    .child("连接目标、认证方式和跳板不会在预览中变更。")
                    .child(import_field(
                        "连接名称",
                        &import.row_name,
                        "编辑导入连接名称",
                    ))
                    .child(import_field(
                        "连接分组",
                        &import.row_group,
                        "编辑导入连接分组",
                    ))
                    .child(
                        div()
                            .flex()
                            .gap_2()
                            .child(
                                secondary("cancel-edit-import-row", cx)
                                    .label("返回预览")
                                    .on_click(cx.listener(|view, _, _, cx| {
                                        view.asset_import.editing = None;
                                        view.asset_import.error = None;
                                        cx.notify();
                                    })),
                            )
                            .child(
                                primary("apply-edit-import-row").label("应用修改").on_click(
                                    cx.listener(|view, _, _, cx| view.apply_import_row(cx)),
                                ),
                            ),
                    )
                    .into_any_element()
            }
            (Ok(preview), None, None) => {
                let selected = preview.selected_names();
                let ids = preview.selected_ids();
                let existing = ImportIndex::from_store(&preview.baseline);
                let group = import.default_group.read(cx).value();
                let default_issue = validate_metadata("导入", &group).err();
                let issue = |row| {
                    Preview::row_issue(row, &existing, &selected).or_else(|| {
                        Preview::route_missing(row, &ids)
                            .then_some("请先选中原文件中的完整跳板链。")
                    })
                };
                let invalid_selection = preview
                    .rows
                    .iter()
                    .any(|row| row.selected && issue(row).is_some());
                can_commit = !import.expired
                    && import.task.is_none()
                    && (!ids.is_empty() || preview.include_groups)
                    && default_issue.is_none()
                    && !invalid_selection;
                let filter = import.filter(cx);
                let matching: Vec<_> = preview
                    .rows
                    .iter()
                    .enumerate()
                    .filter(|(_, row)| row.matches(&filter))
                    .collect();
                let pages = matching.len().div_ceil(PAGE_ROWS).max(1);
                let page = import.page.min(pages - 1);
                let start = page * PAGE_ROWS;
                div()
                    .flex()
                    .flex_col()
                    .gap_2()
                    .child(
                        div()
                            .text_size(px(TEXT_SMALL))
                            .text_color(theme.muted)
                            .child(format!(
                                "候选 {} 项 · 已选 {} 项 · 无效记录 {} 项",
                                preview.rows.len(),
                                ids.len(),
                                preview.omitted
                            )),
                    )
                    .child(
                        div()
                            .flex()
                            .gap_2()
                            .child(div().flex_1().child(import_field(
                                "筛选",
                                &import.filter,
                                "按名称或主机筛选导入项",
                            )))
                            .child(div().flex_1().child(import_field(
                                "未指定分组时使用",
                                &import.default_group,
                                "导入默认分组",
                            ))),
                    )
                    .children(default_issue.map(|error| error_text(error, theme)))
                    .children(
                        invalid_selection.then(|| {
                            error_text("已选项存在名称冲突或缺少跳板，请核对后确认。", theme)
                        }),
                    )
                    .child(
                        div()
                            .flex()
                            .flex_wrap()
                            .gap_2()
                            .child(
                                secondary("select-available-import", cx)
                                    .label("全选可用")
                                    .disabled_with_cursor(matching.is_empty())
                                    .on_click(cx.listener(|view, _, _, cx| {
                                        let query = view.asset_import.filter(cx);
                                        if let Some(Ok(preview)) = &mut view.asset_import.preview {
                                            preview.select_usable(&query);
                                        }
                                        view.asset_import.error = None;
                                        cx.notify();
                                    })),
                            )
                            .child(
                                secondary("clear-import-selection", cx)
                                    .label("清空选择")
                                    .disabled_with_cursor(ids.is_empty())
                                    .on_click(cx.listener(|view, _, _, cx| {
                                        if let Some(Ok(preview)) = &mut view.asset_import.preview {
                                            for row in &mut preview.rows {
                                                row.selected = false;
                                            }
                                        }
                                        view.asset_import.error = None;
                                        cx.notify();
                                    })),
                            )
                            .child(div().text_color(theme.muted).child(format!(
                                "筛选结果 {} 项 · 第 {}/{} 页",
                                matching.len(),
                                page + 1,
                                pages
                            )))
                            .child(
                                secondary("import-prev-page", cx)
                                    .label("上一页")
                                    .disabled_with_cursor(page == 0)
                                    .on_click(cx.listener(move |view, _, _, cx| {
                                        view.asset_import.page = page.saturating_sub(1);
                                        cx.notify();
                                    })),
                            )
                            .child(
                                secondary("import-next-page", cx)
                                    .label("下一页")
                                    .disabled_with_cursor(page + 1 >= pages)
                                    .on_click(cx.listener(move |view, _, _, cx| {
                                        view.asset_import.page = (page + 1).min(pages - 1);
                                        cx.notify();
                                    })),
                            ),
                    )
                    .children(
                        matching
                            .is_empty()
                            .then(|| div().text_color(theme.muted).child("没有符合条件的连接。")),
                    )
                    .child(
                        div()
                            .id("asset-import-preview-rows")
                            .max_h(px(320.))
                            .overflow_y_scroll()
                            .flex()
                            .flex_col()
                            .children(matching.into_iter().skip(start).take(PAGE_ROWS).map(
                                |(index, row)| {
                                    let reason = issue(row);
                                    let group_name = if row.asset.group.is_empty() {
                                        group.trim()
                                    } else {
                                        &row.asset.group
                                    };
                                    div()
                                        .border_b_1()
                                        .border_color(theme.border_soft)
                                        .py_1()
                                        .px_2()
                                        .when(row.selected, |row| row.bg(theme.panel_alt))
                                        .hover(|row| row.bg(theme.hover))
                                        .child(
                                            div()
                                                .flex()
                                                .items_center()
                                                .gap_2()
                                                .child(
                                                    secondary(("toggle-import-row", index), cx)
                                                        .label(if row.selected {
                                                            format!("取消第 {} 项", index + 1)
                                                        } else {
                                                            format!("选择第 {} 项", index + 1)
                                                        })
                                                        .aria_selected(row.selected)
                                                        .disabled_with_cursor(
                                                            !row.selected && reason.is_some(),
                                                        )
                                                        .on_click(cx.listener(
                                                            move |view, _, _, cx| {
                                                                view.toggle_import_row(index, cx)
                                                            },
                                                        )),
                                                )
                                                .child(
                                                    div()
                                                        .flex_1()
                                                        .min_w_0()
                                                        .flex()
                                                        .items_center()
                                                        .gap_2()
                                                        .text_size(px(TEXT_SMALL))
                                                        .child(
                                                            div()
                                                                .min_w_0()
                                                                .truncate()
                                                                .font_weight(FontWeight::SEMIBOLD)
                                                                .child(row.asset.name.clone()),
                                                        )
                                                        .child(
                                                            div()
                                                                .min_w_0()
                                                                .truncate()
                                                                .font_family(MONO_FONT)
                                                                .child(
                                                                    Target::from_asset(&row.asset)
                                                                        .title(),
                                                                ),
                                                        )
                                                        .child(
                                                            div()
                                                                .min_w_0()
                                                                .truncate()
                                                                .text_color(theme.muted)
                                                                .child(
                                                                    if group_name.is_empty() {
                                                                        "未分组"
                                                                    } else {
                                                                        group_name
                                                                    }
                                                                    .to_owned(),
                                                                ),
                                                        ),
                                                )
                                                .child(
                                                    secondary(("edit-import-row", index), cx)
                                                        .label(format!("编辑第 {} 项", index + 1))
                                                        .disabled_with_cursor(row.blocked.is_some())
                                                        .on_click(cx.listener(
                                                            move |view, _, window, cx| {
                                                                view.edit_import_row(
                                                                    index, window, cx,
                                                                )
                                                            },
                                                        )),
                                                ),
                                        )
                                        .children(reason.map(|reason| {
                                            div()
                                                .id(("import-row-issue", index))
                                                .role(Role::Status)
                                                .aria_label(reason)
                                                .text_sm()
                                                .text_color(theme.danger)
                                                .child(reason)
                                        }))
                                        .children((!row.route_titles.is_empty()).then(|| {
                                            let path = format!(
                                                "跳板路径 {}",
                                                row.route_titles.join(" → ")
                                            );
                                            div()
                                                .id(("import-route", index))
                                                .role(Role::Label)
                                                .aria_label(path.clone())
                                                .text_sm()
                                                .text_color(theme.muted)
                                                .child(path)
                                        }))
                                },
                            )),
                    )
                    .children((!preview.groups.is_empty()).then(|| {
                        div()
                            .flex()
                            .gap_2()
                            .child(
                                secondary("include-import-groups", cx)
                                    .aria_selected(preview.include_groups)
                                    .label(format!(
                                        "{}文件声明的 {} 个分组",
                                        if preview.include_groups {
                                            "取消导入"
                                        } else {
                                            "导入"
                                        },
                                        preview.groups.len()
                                    ))
                                    .on_click(cx.listener(|view, _, _, cx| {
                                        if let Some(Ok(preview)) = &mut view.asset_import.preview {
                                            preview.include_groups = !preview.include_groups;
                                        }
                                        cx.notify();
                                    })),
                            )
                            .child(
                                secondary("show-import-groups", cx)
                                    .label(if import.show_groups {
                                        "收起分组路径"
                                    } else {
                                        "查看分组路径"
                                    })
                                    .on_click(cx.listener(|view, _, _, cx| {
                                        view.asset_import.show_groups =
                                            !view.asset_import.show_groups;
                                        cx.notify();
                                    })),
                            )
                    }))
                    .children(import.show_groups.then(|| {
                        div()
                            .id("asset-import-group-paths")
                            .max_h(px(65.))
                            .overflow_y_scroll()
                            .children(preview.groups.iter().enumerate().map(|(index, group)| {
                                div()
                                    .id(("import-group-path", index))
                                    .role(Role::Label)
                                    .aria_label(group.clone())
                                    .child(group.clone())
                            }))
                    }))
                    .children((!preview.warnings.is_empty()).then(|| {
                        secondary("show-import-warnings", cx)
                            .label(format!(
                                "{} {} 条解析提示",
                                if import.show_warnings {
                                    "收起"
                                } else {
                                    "查看"
                                },
                                preview.warnings.len()
                            ))
                            .on_click(cx.listener(|view, _, _, cx| {
                                view.asset_import.show_warnings = !view.asset_import.show_warnings;
                                cx.notify();
                            }))
                    }))
                    .children(import.show_warnings.then(|| {
                        div()
                            .id("asset-import-warnings")
                            .max_h(px(65.))
                            .overflow_y_scroll()
                            .children(
                                preview
                                    .warnings
                                    .iter()
                                    .cloned()
                                    .map(|warning| error_text(warning, theme)),
                            )
                    }))
                    .into_any_element()
            }
            (Err(error), _, _) => error_text(error.clone(), theme).into_any_element(),
        };
        Some(
            Dialog::new(cx)
                .open(true)
                .focus_handle(import.focus.clone())
                .accessibility_label("导入连接")
                .close_on_backdrop_press(false)
                .on_ok(|_, _, _| false)
                .on_cancel(move |_, window, cx| {
                    let _ = weak.update(cx, |view, cx| view.close_asset_import(window, cx));
                    true
                })
                .backdrop(DialogBackdrop::new().absolute().inset_0().bg(theme.scrim))
                .popup(
                    DialogPopup::new()
                        .w(size.width)
                        .max_w_full()
                        .h(size.height.min(px(640.)))
                        .overflow_hidden()
                        .flex()
                        .flex_col()
                        .rounded(px(12.))
                        .border_1()
                        .border_color(theme.border)
                        .bg(theme.panel)
                        .shadow_lg()
                        .child(
                            dialog_header("导入连接", theme).child(
                                icon_button("dismiss-asset-import", IconName::X, "关闭导入预览", cx)
                                    .size(px(24.))
                                    .on_click(cx.listener(|view, _, window, cx| view.close_asset_import(window, cx))),
                            ),
                        )
                        .child(
                            div()
                                .id("asset-import-content")
                                .flex_1()
                                .min_h_0()
                                .overflow_y_scroll()
                                .flex()
                                .flex_col()
                                .gap_2()
                                .p_4()
                                .when(import.receipt.is_none(), |body| {
                                    body.child(
                                        div()
                                            .text_size(px(TEXT_SMALL))
                                            .text_color(theme.muted)
                                            .child("支持 OpenSSH config、UTF-8 CSV 和既有连接资产 JSON。仅导入连接元数据，不读取或写入凭据文件。"),
                                    )
                                    .child(div().child(
                                        secondary("choose-import-again", cx)
                                            .label("重新选择文件")
                                            .disabled_with_cursor(import.task.is_some())
                                            .on_click(cx.listener(|view, _, window, cx| {
                                                view.choose_import_file(window, cx)
                                            })),
                                    ))
                                })
                                .child(div().flex_shrink_0().child(content))
                                .children(
                                    import.error.clone().map(|error| error_text(error, theme)),
                                ),
                        )
                        .child(
                            dialog_footer(theme)
                                .child(
                                    secondary("cancel-import", cx)
                                        .h(px(DIALOG_ACTION_HEIGHT))
                                        .px_4()
                                        .track_focus(&import.cancel)
                                        .label(if import.receipt.is_some() {
                                            "关闭"
                                        } else {
                                            "取消"
                                        })
                                        .on_click(cx.listener(|view, _, window, cx| {
                                            view.close_asset_import(window, cx)
                                        })),
                                )
                                .children(
                                    (preview.is_ok()
                                        && import.receipt.is_none()
                                        && import.editing.is_none())
                                    .then(|| {
                                        primary("commit-import")
                                            .h(px(DIALOG_ACTION_HEIGHT))
                                            .px_4()
                                            .label("确认导入")
                                            .disabled_with_cursor(!can_commit)
                                            .on_click(cx.listener(|view, _, _, cx| {
                                                view.commit_asset_import(cx)
                                            }))
                                    }),
                                )
                                .children(import.receipt.is_some().then(|| {
                                    secondary("undo-import", cx).h(px(DIALOG_ACTION_HEIGHT)).px_4().label("撤销本次导入").on_click(
                                        cx.listener(|view, _, window, cx| {
                                            view.undo_asset_import(window, cx)
                                        }),
                                    )
                                })),
                        ),
                )
                .into_any_element(),
        )
    }
}

fn error_text(
    message: impl Into<gpui_kit::SharedString>,
    theme: WorkspaceTheme,
) -> impl IntoElement {
    let message = message.into();
    div()
        .id(message.clone())
        .role(Role::Status)
        .aria_label(message.clone())
        .text_color(theme.danger)
        .child(message)
}

fn import_field(
    label: &'static str,
    input: &Entity<InputState>,
    id: &'static str,
) -> gpui_kit::Div {
    myshelltool_desktop::dialog_style::labeled_field(label, Input::new(input).aria_label(id))
}
