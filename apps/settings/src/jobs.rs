//! 后台线程与界面之间的信箱。
//!
//! 装资源包要下载 2 GB、解 zip、重建索引，只能在工作线程里做；工作线程不能直接碰
//! 界面的信号，所以它往这里放「一行字」，界面每 250 ms 取一次。查目录的结果也顺便
//! 存在这里，省得把 `Catalog` 塞进信号里反复克隆。

use std::sync::Mutex;

use hearclear::release_catalog::Catalog;

/// 一行进度。`done` 为真表示这件事结束了，界面据此把「忙」的标记放下。
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Line {
    pub text: String,
    pub failed: bool,
    pub done: bool,
}

static LINES: Mutex<Vec<Line>> = Mutex::new(Vec::new());
static CATALOG: Mutex<Option<Catalog>> = Mutex::new(None);

/// 记一行普通进度。
pub fn push(text: impl Into<String>) {
    if let Ok(mut lines) = LINES.lock() {
        lines.push(Line {
            text: text.into(),
            failed: false,
            done: false,
        });
    }
}

/// 记一行结束语；`failed` 决定界面上是绿字还是红字。
pub fn done(text: impl Into<String>, failed: bool) {
    if let Ok(mut lines) = LINES.lock() {
        lines.push(Line {
            text: text.into(),
            failed,
            done: true,
        });
    }
}

/// 把攒下的行全部取走。
pub fn drain() -> Vec<Line> {
    match LINES.lock() {
        Ok(mut lines) => std::mem::take(&mut *lines),
        Err(_) => Vec::new(),
    }
}

/// 把查到的目录交给界面。
pub fn set_catalog(catalog: Catalog) {
    if let Ok(mut slot) = CATALOG.lock() {
        *slot = Some(catalog);
    }
}

/// 取走目录（取过就没了，界面拿到后自己存进信号）。
pub fn take_catalog() -> Option<Catalog> {
    match CATALOG.lock() {
        Ok(mut slot) => slot.take(),
        Err(_) => None,
    }
}
