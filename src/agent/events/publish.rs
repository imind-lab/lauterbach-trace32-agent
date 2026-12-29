//! `PartStream` 的发布回调接到 [`Events::publish`] 上的适配器（F6）。
//!
//! **为什么是独立模块而不是 `turn.rs` 里的一个小 struct**：两件事 ——
//! (1) 它回答的问题（「part 更新怎么变成 wire 帧」）与 `turn.rs` 回答的问题
//!     （「一轮怎么走完」）不是同一个；(2) `turn.rs` 已经贴着 500 行门禁
//!     （`tests/source_size.rs`），把这条适配器放进去会把门禁顶红。
//!
//! **为什么需要一个类型而不是闭包**：背压要求发布是 async 的（事件队列满就 await
//! 等空位，见 `direct/rest/state/events.rs`），而 `Arc<dyn Fn(&str, Value)>` 表达
//! 不了 await。所以 `translate::Publish` 是 trait 而不是函数指针类型别名。

use std::sync::Arc;

use serde_json::Value;

use crate::adk::async_trait;
use crate::direct::rest::Core;
use crate::direct::rest::Events;
use crate::direct::translate::Publish;

/// 把 `Core` 的 [`Events::publish`] 包成 `PartStream` 要的 [`Publish`]。
pub(crate) struct CorePublish(pub(crate) Arc<Core>);

#[async_trait]
impl Publish for CorePublish {
    async fn publish(&self, etype: &str, data: Value) {
        self.0.publish(etype, data).await;
    }
}
