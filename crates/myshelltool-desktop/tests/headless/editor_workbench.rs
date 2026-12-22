use super::*;

#[test]
fn dropping_an_unselected_local_file_on_edit_opens_the_editor() {
    let profile = Profile::new();
    let directory = profile.path.join("editor-drop");
    fs::create_dir_all(&directory).unwrap();
    let name = "drag-to-edit.txt";
    fs::write(directory.join(name), b"synthetic editor drop").unwrap();
    let mut harness = Harness::open(&profile);
    harness
        .test
        .simulate_window_resize(harness.window, size(px(1250.), px(840.)));
    harness.update(|view, window, cx| view.start_fixture(window, cx));
    let session = harness.dial();
    harness.accept(session);
    harness.until("file panel is ready", |view, cx| {
        view.sessions[0].files.read(cx).loaded_remote_directory() == Some("/demo")
    });
    harness.click("双栏");
    harness.click("选目录");
    harness
        .test
        .simulate_path_prompt_response(|_| Some(vec![directory]));

    let deadline = Instant::now() + Duration::from_secs(8);
    let (source, target) = loop {
        harness.draw();
        let centers = harness
            .window
            .update(&mut harness.test, |_, window, _| {
                (
                    window.harness_file_item_center(name),
                    window.harness_button_center_by_id("编辑", "edit-local-selected"),
                )
            })
            .unwrap();
        if let (Some(source), Some(target)) = centers {
            break (source, target);
        }
        assert!(Instant::now() < deadline, "missing file or edit button");
        thread::sleep(Duration::from_millis(10));
    };
    let mut drag = VisualTestContext::from_window(harness.window, &harness.test);
    drag.simulate_mouse_down(source, MouseButton::Left, Modifiers::default());
    drag.simulate_mouse_move(
        source + point(px(-30.), px(5.)),
        MouseButton::Left,
        Modifiers::default(),
    );
    drag.simulate_mouse_move(target, MouseButton::Left, Modifiers::default());
    drag.simulate_mouse_up(target, MouseButton::Left, Modifiers::default());
    harness.until("dropped local file opens in the editor", |view, cx| {
        let editor = view.editor.read(cx);
        editor.is_open() && !editor.has_pending_operations(cx)
    });
    assert!(harness.has_accessibility_text("文件正文"));
}

#[test]
fn regex_preview_requires_apply_and_is_one_undo_with_utf8_crlf() {
    let profile = Profile::new();
    fs::create_dir_all(&profile.path).unwrap();
    let path = profile.path.join("regex-synthetic.txt");
    let original = "中文=12\r\n乙=34\r\n";
    fs::write(&path, original).unwrap();
    let mut harness = Harness::open(&profile);
    harness
        .test
        .simulate_window_resize(harness.window, size(px(1168.), px(744.)));
    open_editor_fixture(&mut harness, path.clone());
    harness.keys("ctrl-shift-f");
    // The harness uses GPUI's virtual platform clipboard.
    harness
        .test
        .write_to_clipboard(gpui::ClipboardItem::new_string(r"^(\p{L}+)=(\d+)$".into()));
    harness.keys("ctrl-v tab");
    harness
        .test
        .write_to_clipboard(gpui::ClipboardItem::new_string("$2:$1".into()));
    harness.keys("ctrl-v");
    harness.click("正则");
    harness
        .test
        .executor()
        .advance_clock(Duration::from_millis(200));
    harness.draw();
    assert!(harness.has_accessibility_text("1/2"));
    harness.click("全部替换");
    assert!(harness.has_accessibility_text("替换预览 · 2 处"));
    assert!(!harness.read(|view, cx| view.editor.read(cx).has_unsaved(cx)));
    harness.click("取消预览");
    assert!(!harness.read(|view, cx| view.editor.read(cx).has_unsaved(cx)));
    harness.click("全部替换");
    assert!(harness.has_accessibility_text("替换预览 · 2 处"));
    harness.click("应用替换");
    assert!(harness.read(|view, cx| view.editor.read(cx).has_unsaved(cx)));
    harness.click("关闭替换");
    harness.keys("ctrl-z");
    assert!(!harness.read(|view, cx| view.editor.read(cx).has_unsaved(cx)));
    harness.keys("ctrl-y ctrl-s");
    harness.until("save regex replacement", |view, cx| {
        !view.editor.read(cx).has_unsaved(cx)
    });
    assert_eq!(fs::read(&path).unwrap(), "12:中文\r\n34:乙\r\n".as_bytes());
}

#[test]
fn read_only_and_invalid_config_saves_keep_original_files() {
    let profile = Profile::new();
    fs::create_dir_all(&profile.path).unwrap();
    let source = profile.path.join("readonly.txt");
    fs::write(&source, b"protected").unwrap();
    let mut mode = fs::metadata(&source).unwrap().permissions();
    mode.set_readonly(true);
    fs::set_permissions(&source, mode).unwrap();
    let mut harness = Harness::open(&profile);
    open_editor_fixture(&mut harness, source.clone());
    assert!(harness.has_accessibility_text("只读 · 可查找、复制或另存副本"));
    harness.keys("ctrl-f");
    assert!(harness.has_accessibility_text("查找文字"));
    harness.keys("escape ctrl-shift-f");
    assert!(!harness.has_accessibility_text("替换为"));
    harness.keys("ctrl-s");
    assert!(harness.has_accessibility_text("原文件是只读的"));
    assert_eq!(fs::read(&source).unwrap(), b"protected");
    #[cfg(windows)]
    {
        let mut mode = fs::metadata(&source).unwrap().permissions();
        mode.set_readonly(false);
        fs::set_permissions(&source, mode).unwrap();
    }

    let json = profile.path.join("invalid-save.json");
    fs::write(&json, b"{\"count\":1}").unwrap();
    open_editor_fixture(&mut harness, json.clone());
    harness.keys("ctrl-a x ctrl-s");
    harness.until("invalid config write finished", |view, cx| {
        !view.editor.read(cx).has_pending_operations(cx)
    });
    assert!(harness.has_accessibility_text("JSON 语法校验失败"));
    assert!(harness.read(|view, cx| view.editor.read(cx).has_unsaved(cx)));
    assert_eq!(fs::read(&json).unwrap(), b"{\"count\":1}");
}

fn open_editor_fixture(harness: &mut Harness, path: PathBuf) {
    harness.update(|view, window, cx| {
        view.editor.update(cx, |editor, cx| {
            editor.open(EditorTarget::Local(path), window, cx);
        })
    });
    harness.until("open synthetic editor file", |view, cx| {
        !view.editor.read(cx).has_pending_operations(cx)
    });
    harness.draw();
}

#[test]
fn backup_preview_keeps_unsaved_source_and_exports_only_to_a_new_path() {
    let profile = Profile::new();
    fs::create_dir_all(&profile.path).unwrap();
    let source = profile.path.join("history-source.txt");
    let copy = profile.path.join("history-copy.txt");
    let occupied = profile.path.join("occupied-copy.txt");
    fs::write(&source, b"original").unwrap();
    fs::write(&occupied, b"occupied").unwrap();
    let mut harness = Harness::open(&profile);
    harness
        .test
        .simulate_window_resize(harness.window, size(px(1168.), px(800.)));
    open_editor_fixture(&mut harness, source.clone());
    harness.keys("ctrl-a x ctrl-s");
    harness.until("generate a local backup", |view, cx| {
        !view.editor.read(cx).has_unsaved(cx)
    });
    harness.keys("ctrl-a z");
    harness.click("保存草稿");
    harness.until("preserve the original tab draft", |view, cx| {
        !view.editor.read(cx).has_pending_operations(cx)
    });
    let draft_path = fs::read_dir(profile.path.join("editor/drafts"))
        .unwrap()
        .next()
        .unwrap()
        .unwrap()
        .path();
    let draft = fs::read(&draft_path).unwrap();
    let source_edits = harness.read(|view, cx| view.editor.read(cx).close_documents(cx).unwrap());
    harness.click("备份");
    harness.until("open backup list", |view, cx| {
        !view.editor.read(cx).has_pending_operations(cx)
    });
    harness.click("查看备份 1 · 8 字节");
    harness.until("open the selected backup tab", |view, cx| {
        !view.editor.read(cx).has_pending_operations(cx)
    });
    assert!(harness.has_accessibility_text("history-source.txt（备份 1）"));
    assert!(harness.has_accessibility_text("history-source.txt（未保存）"));
    assert!(harness.has_accessibility_text("只读备份"));
    assert!(!harness.has_accessibility_text("允许一次 MCP 文本建议"));
    harness.keys("ctrl-a a ctrl-s");
    assert_eq!(fs::read(&source).unwrap(), b"x");
    for (destination, status) in [
        (&source, "原文件路径已保留"),
        (&occupied, "已有文件已保留"),
        (&copy, "已保存只读备份的副本"),
    ] {
        harness.click("另存为");
        assert!(harness.test.did_prompt_for_new_path());
        harness
            .test
            .simulate_new_path_selection(|_| Some(destination.clone()));
        harness.until("save without replacing any existing file", |view, cx| {
            !view.editor.read(cx).has_pending_operations(cx)
        });
        assert!(harness.has_accessibility_text(status));
    }
    assert_eq!(fs::read(&copy).unwrap(), b"original");
    assert_eq!(fs::read(&source).unwrap(), b"x");
    assert_eq!(fs::read(&occupied).unwrap(), b"occupied");
    assert_eq!(fs::read(&draft_path).unwrap(), draft);
    assert_eq!(
        harness.read(|view, cx| view.editor.read(cx).close_documents(cx).unwrap()),
        source_edits
    );
    harness.click_button_by_id("关闭", "editor-close");
    assert!(!harness.test.has_pending_prompt());
    assert!(!harness.has_accessibility_text("只读备份"));
    assert!(harness.has_accessibility_text("history-source.txt（未保存）"));
}

#[test]
fn remote_backup_preview_copies_original_bytes_and_preserves_the_edited_document() {
    const SOURCE: &str = "/demo/hello.txt";
    const COPY: &str = "/demo/示例/backup-copy.txt";
    let profile = Profile::new();
    let mut harness = Harness::open(&profile);
    harness
        .test
        .simulate_window_resize(harness.window, size(px(1168.), px(800.)));
    harness.update(|view, window, cx| {
        view.fixture = Some(Rc::new(
            myshelltool_desktop::transport::fixture::start_editor_fixture(
                view.runtime.handle(),
                false,
            )
            .unwrap(),
        ));
        view.start_fixture(window, cx);
    });
    let id = harness.dial();
    harness.accept(id);
    let client = editor_fixture_client(&harness, id);
    let original = harness.read(|view, _| {
        view.runtime
            .block_on(client.read_file(SOURCE, 128))
            .unwrap()
    });
    harness.update(|view, window, cx| view.open_editor_workspace(window, cx));
    harness.click("按远程路径…");
    paste_editor_path(&mut harness, SOURCE);
    harness.click("打开");
    harness.until("open source document", |view, cx| {
        !view.editor.read(cx).has_pending_operations(cx)
    });
    harness.keys("ctrl-a x ctrl-s");
    harness.test.simulate_prompt_answer("备份并保存");
    harness.until("save updated source and capture the backup", |view, cx| {
        !view.editor.read(cx).has_unsaved(cx)
    });
    harness.keys("ctrl-a z");
    let working = harness.read(|view, cx| view.editor.read(cx).close_documents(cx).unwrap());
    harness.click("备份");
    harness.until("load the remote backup list", |view, cx| {
        !view.editor.read(cx).has_pending_operations(cx)
    });
    harness.click(&format!("查看备份 1 · {} 字节", original.len()));
    harness.until("open reviewed backup preview", |view, cx| {
        !view.editor.read(cx).has_pending_operations(cx)
    });
    assert!(harness.has_accessibility_text("只读备份"));
    prepare_remote_copy(&mut harness, "另存为", COPY);
    assert!(harness.has_accessibility_text("版本 只读备份"));
    harness.click("确认创建副本");
    harness.until("save backup to a new remote path", |view, cx| {
        !view.editor.read(cx).has_pending_operations(cx)
    });
    assert_eq!(
        harness.read(|view, _| view.runtime.block_on(client.read_file(COPY, 128)).unwrap()),
        original
    );
    assert_eq!(
        harness.read(|view, _| view
            .runtime
            .block_on(client.read_file(SOURCE, 128))
            .unwrap()),
        b"x"
    );
    assert_eq!(
        harness.read(|view, cx| view.editor.read(cx).close_documents(cx).unwrap()),
        working
    );
}

fn editor_fixture_client(harness: &Harness, id: usize) -> myshelltool_desktop::files::FileClient {
    harness.read(|view, _| {
        view.sessions
            .iter()
            .find(|session| session.id == id)
            .unwrap()
            .transport
            .as_ref()
            .unwrap()
            .file_client()
    })
}

fn paste_editor_path(harness: &mut Harness, path: &str) {
    harness
        .test
        .write_to_clipboard(gpui::ClipboardItem::new_string(path.into()));
    harness.keys("ctrl-v");
}

fn prepare_remote_copy(harness: &mut Harness, action: &str, path: &str) {
    harness.click(action);
    paste_editor_path(harness, path);
    harness.click("核对远程目标");
    harness.until("inspect remote copy destination", |view, cx| {
        !view.editor.read(cx).has_pending_operations(cx)
    });
}

#[test]
fn remote_editor_copy_uploads_and_reviews_an_existing_target_before_replacing() {
    let profile = Profile::new();
    fs::create_dir_all(&profile.path).unwrap();
    let local = profile.path.join("upload-copy-source.txt");
    fs::write(&local, b"local disk baseline").unwrap();
    let mut harness = Harness::open(&profile);
    harness
        .test
        .simulate_window_resize(harness.window, size(px(1168.), px(800.)));
    harness.update(|view, window, cx| {
        view.fixture = Some(Rc::new(
            myshelltool_desktop::transport::fixture::start_editor_fixture(
                view.runtime.handle(),
                false,
            )
            .unwrap(),
        ));
        view.start_fixture(window, cx);
    });
    let id = harness.dial();
    harness.accept(id);
    let client = editor_fixture_client(&harness, id);
    harness.update(|view, window, cx| view.start_fixture(window, cx));
    let alternate = harness.dial();
    harness.accept(alternate);
    harness.update(|view, window, cx| view.activate(id, window, cx));
    let host = harness.read(|view, _| {
        view.sessions
            .iter()
            .find(|session| session.id == id)
            .unwrap()
            .target
            .title()
    });
    open_editor_fixture(&mut harness, local.clone());
    harness.keys("ctrl-a x");
    harness.click("保存草稿");
    harness.until("save source draft", |view, cx| {
        !view.editor.read(cx).has_pending_operations(cx)
    });
    let original = harness.read(|view, cx| view.editor.read(cx).close_documents(cx).unwrap());
    let draft_path = fs::read_dir(profile.path.join("editor/drafts"))
        .unwrap()
        .next()
        .unwrap()
        .unwrap()
        .path();
    let draft = fs::read(&draft_path).unwrap();
    let path = "/demo/示例/from-local.txt";
    prepare_remote_copy(&mut harness, "上传到远端", path);
    assert!(harness.has_accessibility_text("创建远程副本？"));
    for text in [
        host.as_str(),
        path,
        "upload-copy-source.txt",
        "当前未保存的编辑",
        "1 字节",
        "SHA-256",
    ] {
        assert!(
            harness.has_accessibility_text(text),
            "missing prompt detail {text}"
        );
    }
    assert!(harness.read(|view, _| view.runtime.block_on(client.stat(path)).unwrap().is_none()));
    harness.click("确认创建副本");
    harness.until("write confirmed remote copy", |view, cx| {
        !view.editor.read(cx).has_pending_operations(cx)
    });
    assert!(harness.has_accessibility_text("远程副本已保存"));
    assert_eq!(
        harness.read(|view, _| view.runtime.block_on(client.read_file(path, 128)).unwrap()),
        b"x"
    );
    assert_eq!(fs::read(&local).unwrap(), b"local disk baseline");
    assert_eq!(fs::read(draft_path).unwrap(), draft);
    assert_eq!(
        harness.read(|view, cx| view.editor.read(cx).close_documents(cx).unwrap()),
        original
    );

    prepare_remote_copy(&mut harness, "上传到远端", path);
    assert!(!harness.test.has_pending_prompt());
    assert!(harness.has_accessibility_text("核对覆盖目标的差异"));
    harness.keys("escape");
    prepare_remote_copy(&mut harness, "上传到远端", "/demo/not-a-folder/unknown.txt");
    assert!(!harness.test.has_pending_prompt());
    assert!(harness.has_accessibility_text("解析远端路径"));
    assert_eq!(
        harness.read(|view, _| view.runtime.block_on(client.read_file(path, 128)).unwrap()),
        b"x"
    );
    harness.keys("ctrl-a y");
    prepare_remote_copy(&mut harness, "上传到远端", path);
    assert!(harness.has_accessibility_text("核对覆盖目标的差异"));
    harness.update(|view, window, cx| {
        view.activate(alternate, window, cx);
        view.activate(id, window, cx);
    });
    harness.click("备份并覆盖目标");
    assert!(harness.has_accessibility_text("SSH 会话已变化"));
    assert_eq!(
        harness.read(|view, _| view.runtime.block_on(client.read_file(path, 128)).unwrap()),
        b"x"
    );
    prepare_remote_copy(&mut harness, "上传到远端", path);
    assert!(harness.has_accessibility_text(&host));
    assert!(harness.has_accessibility_text("SHA-256"));
    assert!(harness.has_accessibility_text("保存原件备份"));
    harness.click("备份并覆盖目标");
    harness.until("replace the reviewed remote destination", |view, cx| {
        !view.editor.read(cx).has_pending_operations(cx)
    });
    assert!(harness.has_accessibility_text("已备份并覆盖远程目标"));
    assert_eq!(
        harness.read(|view, _| view.runtime.block_on(client.read_file(path, 128)).unwrap()),
        b"y"
    );
    assert_eq!(fs::read(&local).unwrap(), b"local disk baseline");
    harness.click("按远程路径…");
    paste_editor_path(&mut harness, path);
    harness.click("打开");
    harness.until("open the replaced target", |view, cx| {
        !view.editor.read(cx).has_pending_operations(cx)
    });
    harness.click("备份");
    harness.until("original is recoverable from target history", |view, cx| {
        !view.editor.read(cx).has_pending_operations(cx)
    });
    assert!(harness.has_accessibility_text("查看备份 1 · 1 字节"));
}

#[test]
fn remote_editor_copy_retains_working_document_and_revokes_an_old_session_review() {
    let profile = Profile::new();
    let mut harness = Harness::open(&profile);
    harness
        .test
        .simulate_window_resize(harness.window, size(px(1168.), px(800.)));
    harness.update(|view, window, cx| {
        view.fixture = Some(Rc::new(
            myshelltool_desktop::transport::fixture::start_editor_fixture(
                view.runtime.handle(),
                false,
            )
            .unwrap(),
        ));
        view.start_fixture(window, cx);
    });
    let first = harness.dial();
    harness.accept(first);
    harness.update(|view, window, cx| view.start_fixture(window, cx));
    let second = harness.dial();
    harness.accept(second);
    let client = editor_fixture_client(&harness, second);
    harness.update(|view, window, cx| view.open_editor_workspace(window, cx));
    harness.click("按远程路径…");
    paste_editor_path(&mut harness, "/demo/hello.txt");
    harness.click("打开");
    harness.until(
        "open fixture document from the selected SSH session",
        |view, cx| !view.editor.read(cx).has_pending_operations(cx),
    );
    harness.keys("ctrl-a z");
    let original = harness.read(|view, cx| view.editor.read(cx).close_documents(cx).unwrap());
    assert_eq!(original.len(), 1);
    let stale = "/demo/示例/revoked.txt";
    prepare_remote_copy(&mut harness, "另存为", stale);
    assert!(harness.has_accessibility_text("创建远程副本？"));
    harness.update(|view, window, cx| {
        view.activate(first, window, cx);
        view.activate(second, window, cx);
    });
    harness.click("确认创建副本");
    harness.draw();
    assert!(harness.has_accessibility_text("SSH 会话已变化"));
    assert!(harness.read(|view, _| view.runtime.block_on(client.stat(stale)).unwrap().is_none()));

    let race = "/demo/示例/appeared.txt";
    prepare_remote_copy(&mut harness, "另存为", race);
    assert!(harness.has_accessibility_text("创建远程副本？"));
    harness.read(|view, _| {
        view.runtime
            .block_on(client.write_editor_new(race, b"other writer".to_vec()))
            .unwrap();
    });
    harness.click("确认创建副本");
    harness.until(
        "do not replace concurrent remote destination",
        |view, cx| !view.editor.read(cx).has_pending_operations(cx),
    );
    assert!(harness.has_accessibility_text("目标已存在"));
    assert_eq!(
        harness.read(|view, _| view.runtime.block_on(client.read_file(race, 128)).unwrap()),
        b"other writer"
    );

    let path = "/demo/示例/from-remote.txt";
    prepare_remote_copy(&mut harness, "另存为", path);
    harness.click("确认创建副本");
    harness.until(
        "copy remote document into another verified directory",
        |view, cx| !view.editor.read(cx).has_pending_operations(cx),
    );
    assert!(harness.has_accessibility_text("远程副本已保存"));
    assert_eq!(
        harness.read(|view, _| view.runtime.block_on(client.read_file(path, 128)).unwrap()),
        b"z"
    );
    assert_eq!(
        harness.read(|view, _| view
            .runtime
            .block_on(client.read_file("/demo/hello.txt", 128))
            .unwrap()),
        "SSH 回环示例文件\n".as_bytes()
    );
    assert_eq!(
        harness.read(|view, cx| view.editor.read(cx).close_documents(cx).unwrap()),
        original
    );

    prepare_remote_copy(&mut harness, "另存为", race);
    assert!(harness.has_accessibility_text("核对覆盖目标的差异"));
    harness.click("备份并覆盖目标");
    harness.until(
        "overwrite a reviewed remote file with a remote document",
        |view, cx| !view.editor.read(cx).has_pending_operations(cx),
    );
    assert!(harness.has_accessibility_text("已备份并覆盖远程目标"));
    assert_eq!(
        harness.read(|view, _| view.runtime.block_on(client.read_file(race, 128)).unwrap()),
        b"z"
    );
    assert_eq!(
        harness.read(|view, cx| view.editor.read(cx).close_documents(cx).unwrap()),
        original
    );

    let after_disconnect = "/demo/示例/disconnected.txt";
    let observer = editor_fixture_client(&harness, first);
    prepare_remote_copy(&mut harness, "另存为", after_disconnect);
    assert!(harness.has_accessibility_text("创建远程副本？"));
    harness.update(|view, _, cx| view.disconnect(second, cx));
    harness.click("确认创建副本");
    assert!(harness.has_accessibility_text("SSH 会话已变化"));
    assert!(harness.read(|view, _| {
        view.runtime
            .block_on(observer.stat(after_disconnect))
            .unwrap()
            .is_none()
    }));
}

#[test]
fn draft_recovery_offers_three_actions_and_does_not_reopen_a_saved_draft() {
    let profile = Profile::new();
    fs::create_dir_all(&profile.path).unwrap();
    let path = profile.path.join("draft-fixture.txt");
    fs::write(&path, b"disk baseline").unwrap();
    {
        let mut first = Harness::open(&profile);
        first
            .test
            .simulate_window_resize(first.window, size(px(1168.), px(800.)));
        open_editor_fixture(&mut first, path.clone());
        first.keys("ctrl-a x");
        first.click("保存草稿");
        first.until("explicit draft save", |view, cx| {
            !view.editor.read(cx).has_pending_operations(cx)
        });
        assert!(first.has_accessibility_text("草稿已保存到本机"));
        assert_eq!(fs::read(&path).unwrap(), b"disk baseline");
    }
    {
        let mut second = Harness::open(&profile);
        second
            .test
            .simulate_window_resize(second.window, size(px(1168.), px(800.)));
        open_editor_fixture(&mut second, path.clone());
        assert!(second.has_accessibility_text("发现尚未写入当前文件的草稿"));
        assert!(second.has_accessibility_text("丢弃草稿…"));
        second.click("保留草稿");
        assert!(!second.has_accessibility_text("发现尚未写入当前文件的草稿"));
        assert!(!second.read(|view, cx| view.editor.read(cx).has_unsaved(cx)));
        assert_eq!(fs::read(&path).unwrap(), b"disk baseline");
        second.click("加载草稿");
        second.until("manual reinspection ready", |view, cx| {
            !view.editor.read(cx).has_pending_operations(cx)
        });
        second.test.simulate_prompt_answer("恢复这份草稿");
        second.until("restore marks unsaved", |view, cx| {
            view.editor.read(cx).has_unsaved(cx) && !view.editor.read(cx).has_pending_operations(cx)
        });
        assert_eq!(fs::read(&path).unwrap(), b"disk baseline");
        second.keys("ctrl-s");
        second.until("guarded save and draft cleanup", |view, cx| {
            !view.editor.read(cx).has_unsaved(cx)
        });
        assert_eq!(fs::read(&path).unwrap(), b"x");
    }
    let mut reopened = Harness::open(&profile);
    open_editor_fixture(&mut reopened, path);
    assert!(!reopened.has_accessibility_text("发现尚未写入当前文件的草稿"));
    reopened.click("加载草稿");
    reopened.until("cleared draft lookup", |view, cx| {
        !view.editor.read(cx).has_pending_operations(cx)
    });
    assert!(reopened.has_accessibility_text("没有已保存的草稿"));
}

#[test]
fn saves_a_draft_for_the_save_as_destination_and_preserves_the_source_draft() {
    let profile = Profile::new();
    fs::create_dir_all(&profile.path).unwrap();
    let source = profile.path.join("draft-source.txt");
    let destination = profile.path.join("draft-destination.txt");
    fs::write(&source, b"disk baseline").unwrap();
    {
        let mut harness = Harness::open(&profile);
        harness
            .test
            .simulate_window_resize(harness.window, size(px(1168.), px(800.)));
        open_editor_fixture(&mut harness, source.clone());
        harness.keys("ctrl-a x");
        harness.click("保存草稿");
        harness.until("save source draft", |view, cx| {
            !view.editor.read(cx).has_pending_operations(cx)
        });
        harness.click("另存为");
        harness
            .test
            .simulate_new_path_selection(|_| Some(destination.clone()));
        harness.until("save copy at a new path", |view, cx| {
            !view.editor.read(cx).has_pending_operations(cx)
                && !view.editor.read(cx).has_unsaved(cx)
        });
        harness.keys("ctrl-a z");
        harness.click("保存草稿");
        harness.until("save destination draft", |view, cx| {
            !view.editor.read(cx).has_pending_operations(cx)
        });
        assert!(harness.has_accessibility_text("草稿已保存到本机"));
    }
    let mut reopened = Harness::open(&profile);
    open_editor_fixture(&mut reopened, source.clone());
    assert!(reopened.has_accessibility_text("发现尚未写入当前文件的草稿"));
    open_editor_fixture(&mut reopened, destination.clone());
    assert!(reopened.has_accessibility_text("发现尚未写入当前文件的草稿"));
    assert_eq!(fs::read(source).unwrap(), b"disk baseline");
    assert_eq!(fs::read(destination).unwrap(), b"x");
}

#[test]
fn stale_discard_and_recovery_do_not_change_a_new_draft_or_an_unsaved_buffer() {
    let profile = Profile::new();
    fs::create_dir_all(&profile.path).unwrap();
    let path = profile.path.join("draft-race-fixture.txt");
    fs::write(&path, b"original on disk").unwrap();
    {
        let mut first = Harness::open(&profile);
        open_editor_fixture(&mut first, path.clone());
        first.keys("ctrl-a x");
        first.click("保存草稿");
        first.until("seed a synthetic draft", |view, cx| {
            !view.editor.read(cx).has_pending_operations(cx)
        });
    }
    let mut second = Harness::open(&profile);
    second
        .test
        .simulate_window_resize(second.window, size(px(1168.), px(800.)));
    open_editor_fixture(&mut second, path.clone());
    second.keys("ctrl-a z");
    second.click("恢复草稿…");
    assert!(second.test.has_pending_prompt());
    let draft_path = fs::read_dir(profile.path.join("editor/drafts"))
        .unwrap()
        .next()
        .unwrap()
        .unwrap()
        .path();
    let mut changed: serde_json::Value =
        serde_json::from_slice(&fs::read(&draft_path).unwrap()).unwrap();
    changed["content"]["text"] = serde_json::json!("later synthetic draft");
    let later = serde_json::to_vec(&changed).unwrap();
    fs::write(&draft_path, &later).unwrap();
    second.test.simulate_prompt_answer("恢复这份草稿");
    second.until("stale recovery fails closed", |view, cx| {
        !view.editor.read(cx).has_pending_operations(cx)
    });
    assert!(second.has_accessibility_text("草稿已变化"));
    assert_eq!(fs::read(&draft_path).unwrap(), later);

    second.click("丢弃草稿…");
    second.test.simulate_prompt_answer("丢弃这份草稿");
    second.until("stale discard fails closed", |view, cx| {
        !view.editor.read(cx).has_pending_operations(cx)
    });
    assert_eq!(fs::read(&draft_path).unwrap(), later);
    second.keys("ctrl-s");
    second.until(
        "write current unsaved editor and retain different draft",
        |view, cx| !view.editor.read(cx).has_unsaved(cx),
    );
    assert_eq!(fs::read(&path).unwrap(), b"z");
    assert_eq!(fs::read(&draft_path).unwrap(), later);

    drop(second);
    let mut reopened = Harness::open(&profile);
    reopened
        .test
        .simulate_window_resize(reopened.window, size(px(1168.), px(800.)));
    open_editor_fixture(&mut reopened, path.clone());
    reopened.click("丢弃草稿…");
    reopened.test.simulate_prompt_answer("丢弃这份草稿");
    reopened.until("explicit discard of current draft", |view, cx| {
        !view.editor.read(cx).has_pending_operations(cx)
    });
    assert!(!draft_path.exists());
    assert_eq!(fs::read(path).unwrap(), b"z");
}

#[test]
fn editor_reviews_disk_conflicts_and_keeps_draft_when_the_reviewed_file_changes() {
    let profile = Profile::new();
    fs::create_dir_all(&profile.path).unwrap();
    let path = profile.path.join("conflict-synthetic.txt");
    fs::write(&path, b"original").unwrap();
    let mut harness = Harness::open(&profile);
    harness
        .test
        .simulate_window_resize(harness.window, size(px(1168.), px(800.)));
    open_editor_fixture(&mut harness, path.clone());
    harness.keys("ctrl-a z");
    assert!(harness.read(|view, cx| view.editor.read(cx).has_unsaved(cx)));

    fs::write(&path, b"external change").unwrap();
    harness.keys("ctrl-s");
    harness.until("guarded save discovers external edit", |view, cx| {
        !view.editor.read(cx).has_pending_operations(cx)
    });
    harness.click("查看保存差异…");
    harness.until("read-only comparison is ready", |view, cx| {
        !view.editor.read(cx).has_pending_operations(cx)
    });
    assert!(harness.has_accessibility_text("核对保存差异"));
    assert!(harness.has_accessibility_text("左侧是本次审阅的磁盘版本"));
    assert_eq!(fs::read(&path).unwrap(), b"external change");

    fs::write(&path, b"changed again after review").unwrap();
    harness.click("确认覆盖审阅版本…");
    harness.test.simulate_prompt_answer("备份并覆盖");
    harness.until("stale overwrite never commits", |view, cx| {
        !view.editor.read(cx).has_pending_operations(cx)
    });
    assert_eq!(fs::read(&path).unwrap(), b"changed again after review");
    assert!(harness.read(|view, cx| view.editor.read(cx).has_unsaved(cx)));

    let existing = profile.path.join("save-as-existing.txt");
    fs::write(&existing, b"existing destination").unwrap();
    harness.click("另存为");
    assert!(harness.test.did_prompt_for_new_path());
    harness
        .test
        .simulate_new_path_selection(|_| Some(existing.clone()));
    harness.until("save as asks to review occupied destination", |view, cx| {
        !view.editor.read(cx).has_pending_operations(cx)
    });
    assert!(harness.has_accessibility_text("核对覆盖目标的差异"));
    assert_eq!(fs::read(&existing).unwrap(), b"existing destination");
    assert!(harness.has_accessibility_text("save-as-existing.txt"));
    assert!(!harness.has_accessibility_text("重新加载原路径…"));

    harness.click("返回编辑");
    let copy = profile.path.join("save-as-new.txt");
    harness.click("另存为");
    harness
        .test
        .simulate_new_path_selection(|_| Some(copy.clone()));
    harness.until("retain the edited copy at a new path", |view, cx| {
        !view.editor.read(cx).has_unsaved(cx)
    });
    assert_eq!(fs::read(copy).unwrap(), b"z");
    assert_eq!(fs::read(existing).unwrap(), b"existing destination");
    assert_eq!(fs::read(path).unwrap(), b"changed again after review");
}

#[test]
fn local_save_as_review_refuses_stale_and_draft_targets_and_retargets_after_overwrite() {
    let profile = Profile::new();
    fs::create_dir_all(&profile.path).unwrap();
    let source = profile.path.join("overwrite-source.txt");
    let target = profile.path.join("overwrite-target.txt");
    let with_draft = profile.path.join("target-with-draft.txt");
    let draft_appears = profile.path.join("target-draft-appears.txt");
    fs::write(&source, b"source").unwrap();
    fs::write(&target, b"target").unwrap();
    fs::write(&with_draft, b"keep").unwrap();
    fs::write(&draft_appears, b"preserved").unwrap();
    {
        let mut seed = Harness::open(&profile);
        open_editor_fixture(&mut seed, with_draft.clone());
        seed.keys("ctrl-a k");
        seed.click("保存草稿");
        seed.until(
            "seed target draft without opening its label in the next workbench",
            |view, cx| !view.editor.read(cx).has_pending_operations(cx),
        );
    }
    let mut harness = Harness::open(&profile);
    harness
        .test
        .simulate_window_resize(harness.window, size(px(1168.), px(800.)));
    open_editor_fixture(&mut harness, source.clone());
    harness.keys("ctrl-a z");
    harness.click("保存草稿");
    harness.until("save source draft", |view, cx| {
        !view.editor.read(cx).has_pending_operations(cx)
    });
    let review = |harness: &mut Harness, target: &PathBuf| {
        harness.click("另存为");
        harness
            .test
            .simulate_new_path_selection(|_| Some(target.clone()));
        harness.until("review an existing local save-as target", |view, cx| {
            !view.editor.read(cx).has_pending_operations(cx)
        });
    };
    review(&mut harness, &with_draft);
    assert!(harness.has_accessibility_text("目标有独立草稿"));
    assert_eq!(fs::read(with_draft).unwrap(), b"keep");
    review(&mut harness, &draft_appears);
    assert!(harness.has_accessibility_text("核对覆盖目标的差异"));
    {
        let mut later = Harness::open(&profile);
        open_editor_fixture(&mut later, draft_appears.clone());
        later.keys("ctrl-a q");
        later.click("保存草稿");
        later.until(
            "persist a draft after the first window reviewed the target",
            |view, cx| !view.editor.read(cx).has_pending_operations(cx),
        );
    }
    harness.click("备份并覆盖目标");
    harness.until(
        "reject a draft created during overwrite review",
        |view, cx| !view.editor.read(cx).has_pending_operations(cx),
    );
    assert!(harness.has_accessibility_text("目标有独立草稿"));
    assert_eq!(fs::read(draft_appears).unwrap(), b"preserved");
    review(&mut harness, &target);
    assert!(harness.has_accessibility_text("核对覆盖目标的差异"));
    fs::write(&target, b"updated by another writer").unwrap();
    harness.click("备份并覆盖目标");
    harness.until("refuse a stale reviewed target", |view, cx| {
        !view.editor.read(cx).has_pending_operations(cx)
    });
    assert_eq!(fs::read(&target).unwrap(), b"updated by another writer");
    assert!(harness.has_accessibility_text("未覆盖文件"));
    review(&mut harness, &target);
    harness.click("备份并覆盖目标");
    harness.until("save and switch to the target baseline", |view, cx| {
        !view.editor.read(cx).has_unsaved(cx)
    });
    assert!(harness.has_accessibility_text("overwrite-target.txt"));
    assert_eq!(fs::read(&target).unwrap(), b"z");
    assert_eq!(fs::read(&source).unwrap(), b"source");
    harness.click("备份");
    harness.until("open verified target backup", |view, cx| {
        !view.editor.read(cx).has_pending_operations(cx)
    });
    assert!(harness.has_accessibility_text("查看备份 1 · 25 字节"));
    harness.keys("escape");
    open_editor_fixture(&mut harness, source);
    assert!(harness.has_accessibility_text("发现尚未写入当前文件的草稿"));
}

#[test]
fn editor_status_controls_remain_clickable_at_desktop_and_minimum_size() {
    let profile = Profile::new();
    let mut harness = Harness::open(&profile);
    harness.update(|view, window, cx| view.start_fixture(window, cx));
    let id = harness.dial();
    harness.accept(id);
    let remote = harness.read(|view, _| {
        view.sessions
            .iter()
            .find(|session| session.id == id)
            .and_then(|session| session.transport.as_ref())
            .unwrap()
            .file_client()
    });
    harness.update(|view, window, cx| {
        view.editor.update(cx, |editor, cx| {
            editor.open(
                EditorTarget::Remote {
                    path: "/demo/hello.txt".into(),
                    client: remote,
                    identity: None,
                },
                window,
                cx,
            );
        });
    });
    harness.until("load remote synthetic editor document", |view, cx| {
        !view.editor.read(cx).has_pending_operations(cx)
    });
    let mut bom_label = "无 BOM";
    let mut eol_label = "原样 LF";
    for (width, height) in [(1168., 744.), (800., 600.)] {
        harness
            .test
            .simulate_window_resize(harness.window, size(px(width), px(height)));
        harness.draw();
        assert!(harness.has_accessibility_text("行 1，列 1"));
        harness.click("按编码读取…");
        assert!(harness.has_accessibility_text("按编码重新读取"));
        harness.keys("escape");
        harness.click("保存编码…");
        assert!(harness.has_accessibility_text("选择保存编码"));
        harness.click("utf-8");
        harness.click(eol_label);
        eol_label = if eol_label == "原样 LF" {
            "LF"
        } else {
            "CRLF"
        };
        assert!(harness.has_accessibility_text(eol_label));
        harness.click(bom_label);
        bom_label = if bom_label == "无 BOM" {
            "UTF-8 BOM"
        } else {
            "无 BOM"
        };
        assert!(harness.has_accessibility_text(bom_label));

        harness.click("替换");
        assert!(harness.has_accessibility_text("查找文字"));
        harness.click("保存编码…");
        assert!(harness.has_accessibility_text("选择保存编码"));
        harness.keys("escape");
        harness.click("关闭替换");
        assert!(harness.has_accessibility_text("文件正文"));
        for label in [
            "另存为",
            "重新加载",
            "保存草稿",
            "加载草稿",
            "备份",
            "查找",
            "替换",
            "跳行",
        ] {
            let center = harness.button_center(label);
            assert!(
                center.x >= px(0.)
                    && center.x < px(width)
                    && center.y >= px(0.)
                    && center.y < px(height),
                "{width}×{height} {label}: {center:?}"
            );
        }
    }
}

#[test]
fn editor_search_replace_and_jump_preserve_utf8_crlf_and_unsaved_tabs() {
    let profile = Profile::new();
    fs::create_dir_all(&profile.path).unwrap();
    let first = profile.path.join("search-synthetic.txt");
    let second = profile.path.join("other-synthetic.txt");
    let original = "hello 中文\r\nhello 🌿\r\n";
    fs::write(&first, original).unwrap();
    fs::write(&second, "other document").unwrap();
    let mut harness = Harness::open(&profile);
    let open = |harness: &mut Harness, path: &PathBuf| {
        harness.update(|view, window, cx| {
            view.editor.update(cx, |editor, cx| {
                editor.open(EditorTarget::Local(path.clone()), window, cx)
            });
        });
        harness.until("load synthetic editor document", |view, cx| {
            !view.editor.read(cx).has_pending_operations(cx)
        });
        harness.draw();
    };
    open(&mut harness, &first);
    harness.keys("ctrl-f");
    assert!(harness.update(|_, window, cx| window.has_focused_input(cx)));
    harness.keys("h e l l o enter escape");
    harness.keys("ctrl-shift-f");
    assert!(harness.has_accessibility_text("查找文字"));
    harness.keys("h e l l o tab w o r l d");
    harness.click("全部替换");
    assert!(harness.read(|view, cx| view.editor.read(cx).has_unsaved(cx)));
    assert_eq!(fs::read(&first).unwrap(), original.as_bytes());
    harness.click("关闭替换");
    harness.keys("ctrl-g");
    assert!(harness.has_accessibility_text("跳转到行"));
    harness.keys("2 enter");
    assert!(harness.has_accessibility_text("行 2，列 1"));
    harness.keys("ctrl-g");
    assert!(harness.has_accessibility_text("跳转到行"));
    harness.click("查找");
    assert!(!harness.has_accessibility_text("跳转到行"));
    harness.keys("escape");
    open(&mut harness, &second);
    assert!(harness.read(|view, cx| view.editor.read(cx).has_unsaved(cx)));
    harness.click("search-synthetic.txt（未保存）");
    harness.keys("ctrl-s");
    harness.until("save edited UTF-8 CRLF document", |view, cx| {
        !view.editor.read(cx).has_unsaved(cx)
    });
    assert_eq!(
        fs::read(&first).unwrap(),
        "world 中文\r\nworld 🌿\r\n".as_bytes()
    );
    assert_eq!(fs::read_to_string(second).unwrap(), "other document");
}

#[test]
fn markdown_preview_switches_modes_for_the_active_document_and_keeps_source() {
    let profile = Profile::new();
    fs::create_dir_all(&profile.path).unwrap();
    let markdown = profile.path.join("synthetic.md");
    let first_source = "# Local heading\n\n**bold** [label](https://never-fetch.invalid/files)\n\n![alt](file:///hidden-resource)";
    fs::write(&markdown, first_source).unwrap();
    let plain = profile.path.join("another-local.txt");
    fs::write(&plain, "plain synthetic text").unwrap();
    let mut harness = Harness::open(&profile);
    harness.update(|view, window, cx| {
        view.editor.update(cx, |editor, cx| {
            editor.open(EditorTarget::Local(markdown.clone()), window, cx)
        })
    });
    harness.until("load Markdown source", |view, cx| {
        !view.editor.read(cx).has_pending_operations(cx)
    });
    assert!(harness.has_accessibility_text("Markdown 预览"));
    harness.click("仅预览");
    assert!(harness.has_accessibility_text("Markdown 预览"));
    assert!(!harness.has_accessibility_text("文件正文"));
    harness.click("仅编辑");
    assert!(!harness.has_accessibility_text("Markdown 预览"));
    assert!(harness.has_accessibility_text("文件正文"));
    harness.keys("end x");
    assert!(harness.read(|view, cx| view.editor.read(cx).has_unsaved(cx)));
    harness.update(|view, window, cx| {
        view.editor.update(cx, |editor, cx| {
            editor.open(EditorTarget::Local(plain.clone()), window, cx)
        })
    });
    harness.until("load ordinary text", |view, cx| {
        !view.editor.read(cx).has_pending_operations(cx)
    });
    assert!(!harness.has_accessibility_text("Markdown 预览"));
    harness.click("synthetic.md（未保存）");
    harness.click("分栏预览");
    assert!(harness.has_accessibility_text("Markdown 预览"));
    assert!(harness.has_accessibility_text("文件正文"));
    assert_eq!(fs::read_to_string(markdown).unwrap(), first_source);
}
