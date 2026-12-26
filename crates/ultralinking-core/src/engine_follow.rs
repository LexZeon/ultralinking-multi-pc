//! 移动反馈的用法：交过去的键鼠，那台有没有真的跟着动。
//!
//! 不看对方处理器占用，也不猜是网络还是电脑忙：发过去的过边、移动，对方注入之后会回话（见 engine_lane.rs），
//! 迟迟不回就是没跟上。先在屏上说一声，再不回就把键鼠还给本机，人不会对着一台不动的电脑干等。
//! 以后别的动作（切显示器、唤醒……）要用同一套规矩，把「等了多久还没生效」交给 [`judge`] 就行。

use super::*;

/// 等了这么久还没反馈：提示
const SAY: Duration = Duration::from_millis(1000);
/// 等了这么久：键鼠还给本机
const GIVE_BACK: Duration = Duration::from_millis(3000);
/// 刚还回来过、又推过去：这次只等这么久（对方多半还忙着）
const RETRY: Duration = Duration::from_millis(1000);
/// 「还没好」记多久
const REMEMBER: Duration = Duration::from_secs(60);
/// 还回来之后提示再留多久
const TOLD: Duration = Duration::from_secs(4);
/// 本机自己停了这么久：积着的反馈可能还没处理，这一次不判
const OWN_STALL: Duration = Duration::from_millis(750);

#[derive(Clone, Copy, PartialEq, Debug)]
pub(super) enum Verdict {
    Fine,
    Slow,
    GiveBack,
}

/// waiting：最早一次还没生效的等了多久（没有欠着的就是 None）；again：前不久刚因为没反馈还回来过
pub(super) fn judge(waiting: Option<Duration>, again: bool) -> Verdict {
    match waiting {
        Some(w) if w >= if again { RETRY } else { GIVE_BACK } => Verdict::GiveBack,
        Some(w) if w >= SAY => Verdict::Slow,
        _ => Verdict::Fine,
    }
}

#[derive(Default)]
pub(super) struct Follow {
    checked: Option<Instant>,
    /// 屏上正提示着：哪台、提示到什么时候（None = 等它跟上）
    told: Option<(String, Option<Instant>)>,
    /// 没反馈、还回来过的电脑
    gave_up: HashMap<String, Instant>,
}

impl Engine {
    /// 每次 tick（250ms）看一眼
    pub(super) fn follow_tick(&mut self) {
        let now = Instant::now();
        let own_stall = self.follow.checked.replace(now).is_some_and(|t| now - t > OWN_STALL);
        self.follow.gave_up.retain(|_, t| now - *t < REMEMBER);
        let at = match &self.focus {
            Focus::Remote { peer, exit, .. } => Some((peer.clone(), *exit)),
            Focus::Local => None,
        };
        let Some((peer, exit)) = at else {
            // 键鼠已经在本机：「还没跟上」的提示马上收，「还给你了」的留一会儿
            if self.follow.told.as_ref().is_some_and(|(_, until)| until.is_none_or(|t| now >= t)) {
                self.follow_say(None);
            }
            return;
        };
        if own_stall {
            return;
        }
        let waiting = self.lane_waiting(&peer);
        match judge(waiting, self.follow.gave_up.contains_key(&peer)) {
            Verdict::Fine => {
                if waiting.is_none() {
                    self.follow.gave_up.remove(&peer);
                }
                if self.follow.told.is_some() {
                    log::info!("{} 跟上了", self.name_of(&peer));
                    self.follow_say(None);
                }
            }
            Verdict::Slow => {
                if self.follow.told.as_ref().is_none_or(|(p, until)| *p != peer || until.is_some()) {
                    log::info!("{} 没跟上：{}ms 没有反馈", self.name_of(&peer), waiting.unwrap_or_default().as_millis());
                    self.follow_say(Some((peer, None)));
                }
            }
            Verdict::GiveBack => {
                log::warn!("{} {}ms 没有反馈：键鼠还给本机", self.name_of(&peer), waiting.unwrap_or_default().as_millis());
                self.follow.gave_up.insert(peer.clone(), now);
                // 光标回到出去的地方；手还在往外推的话先挡一下，不马上又过去
                self.hub.bumped();
                self.release_local(Some(exit), "noFeedback");
                self.follow_say(Some((peer, Some(now + TOLD))));
            }
        }
    }

    fn follow_say(&mut self, what: Option<(String, Option<Instant>)>) {
        let n = match &what {
            Some((p, until)) => Notice::PeerSlow { dev: Some(p.clone()), name: Some(self.name_of(p)), back: until.is_some() },
            None => Notice::PeerSlow { dev: None, name: None, back: false },
        };
        self.follow.told = what;
        self.notify(n);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn says_first_then_gives_back() {
        let ms = |n| Some(Duration::from_millis(n));
        assert_eq!(judge(None, false), Verdict::Fine);
        assert_eq!(judge(ms(400), false), Verdict::Fine);
        assert_eq!(judge(ms(1200), false), Verdict::Slow);
        assert_eq!(judge(ms(3000), false), Verdict::GiveBack);
        assert_eq!(judge(ms(400), true), Verdict::Fine);
        assert_eq!(judge(ms(1000), true), Verdict::GiveBack);
        assert_eq!(judge(None, true), Verdict::Fine);
    }
}
