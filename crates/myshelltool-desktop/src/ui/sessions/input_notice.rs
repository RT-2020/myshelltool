use myshelltool_desktop::transport::InputError;
use std::time::{Duration, Instant};

const MIN_VISIBLE: Duration = Duration::from_secs(3);

#[derive(Default)]
pub(super) struct InputNotice {
    rejection: Option<Rejection>,
}

struct Rejection {
    reason: InputError,
    visible_since: Option<Instant>,
    later_input_queued: bool,
}

impl InputNotice {
    pub(super) fn record(&mut self, outcome: Result<(), InputError>) -> bool {
        match outcome {
            Ok(()) => {
                if let Some(rejection) = &mut self.rejection {
                    rejection.later_input_queued = true;
                }
                false
            }
            Err(reason) => {
                let changed = self
                    .rejection
                    .as_ref()
                    .is_none_or(|old| old.reason != reason);
                self.rejection = Some(Rejection {
                    reason,
                    visible_since: None,
                    later_input_queued: false,
                });
                changed
            }
        }
    }

    pub(super) fn tick(&mut self, now: Instant, visible: bool) -> bool {
        let Some(rejection) = &mut self.rejection else {
            return false;
        };
        // A later enqueue can succeed in the very same frame as the rejection.
        // Keep the notice readable when the user switches back to this terminal.
        if !visible {
            rejection.visible_since = None;
            return false;
        }
        let since = *rejection.visible_since.get_or_insert(now);
        if rejection.later_input_queued && now.saturating_duration_since(since) >= MIN_VISIBLE {
            self.rejection = None;
            return true;
        }
        false
    }

    pub(super) fn message(&self) -> Option<&'static str> {
        self.rejection
            .as_ref()
            .map(|rejection| match rejection.reason {
                InputError::Full => "发送队列已满，部分输入未发送。请核对终端回显并重输遗漏内容。",
                InputError::Closed => "连接已关闭，本次输入未发送。",
                InputError::TooLarge => "本次输入超出长度限制，请分段粘贴。",
            })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn accepted_input_in_the_same_frame_does_not_hide_the_rejection() {
        let start = Instant::now();
        let mut notice = InputNotice::default();
        assert!(notice.record(Err(InputError::Full)));
        assert!(!notice.record(Ok(())));
        assert!(!notice.tick(start, true));
        assert!(notice.message().unwrap().contains("重输遗漏内容"));
        assert!(!notice.tick(start + MIN_VISIBLE - Duration::from_millis(1), true));
        assert!(notice.tick(start + MIN_VISIBLE, true));
        assert!(notice.message().is_none());
    }

    #[test]
    fn an_unseen_or_new_rejection_stays_visible_until_a_later_input_is_queued() {
        let start = Instant::now();
        let later = start + MIN_VISIBLE * 3;
        let mut notice = InputNotice::default();
        assert!(notice.record(Err(InputError::Full)));
        assert!(!notice.tick(start, true));
        assert!(!notice.tick(later, true));
        assert!(!notice.record(Ok(())));
        assert!(!notice.tick(later, false));
        assert!(!notice.tick(later, true));
        assert!(notice.record(Err(InputError::TooLarge)));
        assert!(!notice.tick(later + MIN_VISIBLE, true));
        assert!(!notice.tick(later + MIN_VISIBLE * 2, true));
        assert!(notice.message().unwrap().contains("分段粘贴"));
        assert!(!notice.record(Ok(())));
        assert!(notice.tick(later + MIN_VISIBLE * 2, true));
    }
}
