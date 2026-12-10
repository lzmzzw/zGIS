//! 桌面与浏览器共享的空间算法与内存导出；取消检查由宿主提供。
use std::cell::Cell;
const MAX_FILE: u64 = 100 * 1024 * 1024;
mod attributes;
pub mod columnar;
pub mod export;
pub mod expression;
pub mod input;
pub mod io;
pub mod registry;
pub mod split;
pub mod tool_search;
mod spatial;
mod statistics;
pub fn analyze(
    name: &str,
    args: &serde_json::Value,
    source: &[serde_json::Value],
    target: Option<&[serde_json::Value]>,
) -> Result<serde_json::Value, String> {
    registry::find(name)
        .ok_or("未知空间工具")?
        .execute(args, source, target)
}
pub fn analyze_columnar(
    name: &str,
    args: &serde_json::Value,
    source: &columnar::ColumnarLayer,
    target: Option<&columnar::ColumnarLayer>,
) -> Result<serde_json::Value, String> {
    spatial::analyze_columnar(name, args, source, target)
}
pub fn spatial_query_columnar_indices(
    source: &columnar::ColumnarLayer,
    predicate: &str,
    bbox: Option<[f64; 4]>,
    target: Option<&columnar::ColumnarLayer>,
) -> Result<Vec<usize>, String> {
    spatial::spatial_query_columnar_indices(source, predicate, bbox, target)
}
type Checkpoint = fn() -> Result<(), String>;
thread_local! { static CHECKPOINT: Cell<Option<Checkpoint>> = const { Cell::new(None) }; }
pub fn checkpoint() -> Result<(), String> {
    CHECKPOINT.with(|hook| hook.get().map_or(Ok(()), |f| f()))
}
pub fn with_checkpoint<T>(hook: Checkpoint, f: impl FnOnce() -> T) -> T {
    struct Restore(Option<Checkpoint>);
    impl Drop for Restore {
        fn drop(&mut self) {
            CHECKPOINT.with(|hook| hook.set(self.0));
        }
    }
    let _restore = Restore(CHECKPOINT.with(|current| current.replace(Some(hook))));
    f()
}
