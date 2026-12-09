use super::*;
use pretty_assertions::assert_eq;

#[test]
fn promoted_banner_uses_picker_hints_and_preserves_the_draft() {
    let width = 40;
    for confirm in [false, true] {
        let (tx, mut rx) = unbounded_channel();
        let mut pane = test_pane(AppEventSender::new(tx));
        let mut keymap = RuntimeKeymap::defaults();
        keymap.list.accept = vec![crate::key_hint::plain(KeyCode::F(/*n*/ 3))];
        keymap.list.cancel = vec![crate::key_hint::plain(KeyCode::F(/*n*/ 2))];
        pane.set_keymap_bindings(&keymap);
        pane.set_composer_text("draft in progress".into(), Vec::new(), Vec::new());
        pane.handle_key_event(KeyEvent::from(KeyCode::Left));
        let draft = pane.composer.draft_snapshot();
        pane.show_actionable_banner(ActionableBanner {
            title: "Usage limit reached".into(),
            description: "Review your usage or keep working with another model.".into(),
            actions: vec![SelectionItem {
                name: "View usage".into(),
                dismiss_on_select: true,
                actions: vec![Box::new(|tx| {
                    tx.send(AppEvent::OpenUrlInBrowser {
                        url: "https://example.com/usage".into(),
                    });
                })],
                ..Default::default()
            }],
            ..Default::default()
        });
        let area = Rect::new(
            /*x*/ 0,
            /*y*/ 0,
            width,
            pane.desired_height(width),
        );
        let rendered = render_snapshot(&pane, area);
        assert!(rendered.contains("View usage"), "{rendered}");
        assert!(rendered.contains("f3 select · f2 back"), "{rendered}");
        if confirm {
            assert_snapshot!(format!("promoted_action_banner_{width}"), rendered);
        }
        assert_eq!(pane.composer.draft_snapshot(), draft);

        let key = if confirm {
            KeyCode::F(/*n*/ 3)
        } else {
            KeyCode::F(/*n*/ 2)
        };
        pane.handle_key_event(KeyEvent::from(key));
        assert!(pane.view_stack.is_empty());
        assert_eq!(pane.composer.draft_snapshot(), draft);
        if confirm {
            assert!(
                matches!(rx.try_recv(), Ok(AppEvent::OpenUrlInBrowser { url })
                    if url == "https://example.com/usage")
            );
        }
        assert!(rx.try_recv().is_err());
    }
}
