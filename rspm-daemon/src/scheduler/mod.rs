#[allow(clippy::module_inception)] // 与 monitor 等模块保持一致的文件布局。
mod scheduler;

pub use scheduler::ScheduleManager;
