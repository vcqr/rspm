#[allow(clippy::module_inception)] // 保持现有公开模块路径稳定。
pub mod monitor;

pub use monitor::Monitor;
