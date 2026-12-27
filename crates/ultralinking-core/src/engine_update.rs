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
            // 正在传文件就等传完（手点的也等）：重启会把传输打断
            if !self.files_moving() && (manual || (auto && self.quiet_for_restart())) {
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

    /// 现在重启不打扰人：没人在用这台电脑。
    /// - 本机的键鼠 1 分钟没人动（系统闲置时间和钩子截到的键鼠取近的那个；本机键鼠正在操控别的电脑也算在动）
    /// - 正操控本机的那台电脑上，人也停下了（它不再说「有人在用」）
    /// 键鼠停在别的电脑上、或别的电脑的光标停在本机上，人走开了也算没人用：不然光标停在哪台，哪台就永远更新不了
    fn quiet_for_restart(&self) -> bool {
        let idle = self.power_idle() >= Duration::from_millis(IDLE_BEFORE_RESTART_MS);
        let driven = self.controlled_by.as_deref().is_some_and(|c| self.power_peer_active(c));
        // 遮着屏多半是人睡了、电脑还在干活：重启会让屏幕突然亮起来，等遮罩关了再更新
        idle && !driven && self.mask_here().is_empty()
    }
}
