//! 引擎里自更新那一部分（规则见 update.rs）：报「新版起来了」、定时看 GitHub、跟着更新的电脑走、闲着时重启安装。

use super::*;
use crate::update::{newer, Want, HEALTHY_AFTER};

/// 自动看 GitHub「最新」版的间隔
const CHECK_EVERY: Duration = Duration::from_secs(3600);
/// 自动更新要等本机多久没人动键鼠
const IDLE_BEFORE_RESTART_MS: u64 = 60_000;

impl Engine {
    pub(super) fn update_tick(&mut self) {
        let now = Instant::now();
        // 新版跑了一会儿没出事：告诉安装脚本，不用回滚
        if !self.update_healthy && now.duration_since(self.epoch) >= HEALTHY_AFTER {
            self.update_healthy = true;
            self.updater.mark_healthy();
        }
        let auto = self.prefs.get("autoUpdate").and_then(|v| v.as_bool()).unwrap_or(true);
        if auto && self.updater.can_auto() {
            if now >= self.update_next {
                self.update_next = now + CHECK_EVERY;
                let _ = self.updater.check(Want::Latest, false);
            }
            // 连着的电脑里有比本机新的：跟着装它那一版（几台最后都到最大的那个版本）
            if let Some(tag) = self.newest_peer_build() {
                if let Ok(()) = self.updater.check(Want::Tag(tag.clone()), false) {
                    log::info!("更新：别的电脑在用 {tag}，本机跟上");
                }
            }
        }
        if let Some((tag, manual)) = self.updater.ready() {
            if manual || (auto && self.quiet_for_restart()) {
                log::info!("更新：重启安装 {tag}（{}）", if manual { "手点的" } else { "本机闲着" });
                if let Ok(tag) = self.updater.install() {
                    self.notify(Notice::UpdateRestart { tag });
                }
            }
        }
    }

    /// 连着的电脑里报的最新版本（比本机新才算）
    fn newest_peer_build(&self) -> Option<String> {
        self.peer_build
            .iter()
            .filter(|(id, _)| self.sessions.contains_key(*id))
            .map(|(_, t)| t)
            .filter(|t| newer(t, self.updater.build()))
            .max_by_key(|t| crate::update::parse(t))
            .cloned()
    }

    /// 现在重启不打扰人：本机 1 分钟没人动键鼠，键鼠没交给别的电脑，也没被别的电脑操控、没在传文件
    fn quiet_for_restart(&self) -> bool {
        let idle = self.cfg.platform.idle_ms().unwrap_or(0) >= IDLE_BEFORE_RESTART_MS;
        idle && matches!(self.focus, Focus::Local) && self.controlled_by.is_none()
    }
}
