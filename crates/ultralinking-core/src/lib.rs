//! UltraLinking Multi PC 核心库：局域网发现、配对、加密连接、按排列交接键鼠、剪贴板。
//! 界面（Tauri）和命令行都只通过 [`engine::Handle`] 使用它。

pub mod agent;
mod backlight;
pub mod bluetooth;
pub mod clipboard;
pub mod control;
pub mod discovery;
pub mod disk;
pub mod engine;
pub mod files;
pub mod geometry;
pub mod input;
pub mod keymap;
pub mod logfile;
pub mod logs;
pub mod mask;
pub mod monitor;
pub mod shared;
pub mod net;
pub mod perms;
pub mod power;
pub mod priority;
pub mod proto;
pub mod screen;
pub mod store;
pub mod switch;
pub mod update;
pub mod wifi;

pub use engine::{start, Config, DeviceView, FoundView, Handle, Notice, Status};
