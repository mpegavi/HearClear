//! 安装器对 `hearclear::release_catalog` 的薄适配。
//!
//! 目录决策与 HTTP 请求都在库里，这里只把名字对回安装器习惯用的那个。

#[cfg(windows)]
pub use hearclear::release_catalog::{
    check_catalog as check, curl, curl_error, Catalog, Download, Upgrade, LIST_FRESHNESS,
};
