//! `Core` 对五个视图的实现（Backend Modularization Task 2 的 impl 部分，
//! 源码行数门禁拆分时从 `state.rs` 搬出）。
//!
//! **搬动而非重写**：方法体逐字来自拆前的 `state.rs`，锁的类型、临界区长度、
//! 加锁顺序（sessions → messages）都不变。少数方法收闭包（`session_update` 等）
//! 是为了把「读旧值 → 判断 → 改」留在同一把锁里，拆开会让判断落到锁外 —— 那
//! 条约束跟着方法体一起搬过来了，注释在 [`super::views`]。
//!
//! 五个 trait 的声明与文档在 [`super::views`]，`Core` 的字段与构造在
//! [`super::Core`]；本文件只做一件事：把每个方法映射到「哪个字段、哪把锁」。

use std::sync::{Arc, Mutex};

use serde_json::{Value, json};

use tokio_util::sync::CancellationToken;

use crate::adk::async_trait;
use crate::config::Config;
use crate::direct::rest::state::{
    AgentSlot, Approvals, Core, Events, RuntimeCache, SessionStore, SettingsView,
};
use crate::direct::shape;

#[async_trait]
impl Events for Core {
    async fn publish(&self, etype: &str, data: Value) {
        let frame = json!({ "kind": "event", "frame": shape::legacy_frame(etype, data) });
        super::events::publish_frame(&self.tx, &frame).await;
    }
}

impl SessionStore for Core {
    fn session_list(&self) -> Vec<(String, Value)> {
        self.sessions
            .lock()
            .unwrap()
            .iter()
            .map(|(k, v)| (k.clone(), v.clone()))
            .collect()
    }

    fn session_get(&self, sid: &str) -> Option<Value> {
        self.sessions.lock().unwrap().get(sid).cloned()
    }

    fn session_ensure(&self, sid: &str, default: impl FnOnce() -> Value) {
        self.sessions
            .lock()
            .unwrap()
            .entry(sid.to_string())
            .or_insert_with(default);
    }

    fn session_insert(&self, sid: &str, sess: &Value) {
        self.sessions
            .lock()
            .unwrap()
            .insert(sid.to_string(), sess.clone());
    }

    fn session_create(&self, sid: &str, sess: &Value) -> Option<()> {
        // 查重与插入同一把锁；消息表也在这一把锁里建（原代码持 `sessions`
        // 锁时顺手 `messages.entry().or_default()`，加锁顺序 sessions →
        // messages 保持不变）。
        let mut sessions = self.sessions.lock().unwrap();
        if sessions.contains_key(sid) {
            return None;
        }
        sessions.insert(sid.to_string(), sess.clone());
        self.messages
            .lock()
            .unwrap()
            .entry(sid.to_string())
            .or_default();
        Some(())
    }

    fn session_update(&self, sid: &str, f: impl FnOnce(&mut Value)) -> Option<Value> {
        let mut sessions = self.sessions.lock().unwrap();
        let sess = sessions.get_mut(sid)?;
        f(sess);
        Some(sess.clone())
    }

    fn session_ensure_and_update<T>(
        &self,
        sid: &str,
        default: impl FnOnce() -> Value,
        f: impl FnOnce(&mut Value) -> T,
    ) -> T {
        let mut sessions = self.sessions.lock().unwrap();
        let entry = sessions.entry(sid.to_string()).or_insert_with(default);
        f(entry)
    }

    fn session_model(&self, sid: &str) -> Option<Value> {
        self.sessions
            .lock()
            .unwrap()
            .get(sid)
            .and_then(|s| s.get("model"))
            .cloned()
    }

    fn messages_of(&self, sid: &str) -> Vec<Value> {
        self.messages
            .lock()
            .unwrap()
            .get(sid)
            .cloned()
            .unwrap_or_default()
    }

    fn message_append(&self, sid: &str, msg: Value) {
        self.messages
            .lock()
            .unwrap()
            .entry(sid.to_string())
            .or_default()
            .push(msg);
    }

    fn message_replace_last(&self, sid: &str, old_id: &str, new: &Value) {
        let mut msgs = self.messages.lock().unwrap();
        // 不匹配时**不改表**是对的（乱改比不改更糟：会把别的消息顶掉），但改前
        // 这条分支什么都不说，于是「写回没生效」在日志里完全看不出来 ——
        // `writeback_message` 静默 no-op 后，assistant 消息永远没有
        // `time.completed`，而排查时没有任何线索。stderr 是本项目的审计通道。
        let last_id = msgs
            .get(sid)
            .and_then(|l| l.last())
            .and_then(|m| m.get("id"))
            .and_then(Value::as_str)
            .unwrap_or("<none>")
            .to_string();
        if let Some(list) = msgs.get_mut(sid)
            && let Some(last) = list.last_mut()
            && last.get("id").and_then(Value::as_str) == Some(old_id)
        {
            *last = new.clone();
            return;
        }
        let new_id = new.get("id").and_then(Value::as_str).unwrap_or("<none>");
        eprintln!(
            "[direct] message writeback skipped for {sid}: last is {last_id}, expected {old_id} (wanted to write {new_id})"
        );
    }

    fn parts_of(&self, msg_id: &str) -> Vec<Value> {
        self.parts
            .lock()
            .unwrap()
            .get(msg_id)
            .map(|c| c.lock().unwrap().clone())
            .unwrap_or_default()
    }

    fn part_insert(&self, msg_id: &str, cell: Arc<Mutex<Vec<Value>>>) {
        self.parts.lock().unwrap().insert(msg_id.to_string(), cell);
    }
}

impl Approvals for Core {
    fn always_allowed_contains(&self, sid: &str, key: &str) -> bool {
        self.always_allowed
            .lock()
            .unwrap()
            .get(sid)
            .is_some_and(|s| s.contains(key))
    }

    fn always_allowed_insert(&self, sid: &str, key: &str) {
        self.always_allowed
            .lock()
            .unwrap()
            .entry(sid.to_string())
            .or_default()
            .insert(key.to_string());
    }

    fn turn_perm_contains(&self, sid: &str, key: &str) -> bool {
        self.turn_perm
            .lock()
            .unwrap()
            .get(sid)
            .is_some_and(|s| s.contains(key))
    }

    fn turn_perm_insert(&self, sid: &str, key: &str) {
        self.turn_perm
            .lock()
            .unwrap()
            .entry(sid.to_string())
            .or_default()
            .insert(key.to_string());
    }

    fn turn_perm_clear(&self, sid: &str) {
        self.turn_perm.lock().unwrap().remove(sid);
    }

    fn pending_perm_len(&self) -> usize {
        self.pending_perm.lock().unwrap().len()
    }

    fn pending_perm_insert(&self, rid: &str, tx: tokio::sync::oneshot::Sender<String>) {
        self.pending_perm
            .lock()
            .unwrap()
            .insert(rid.to_string(), tx);
    }

    fn pending_perm_meta_insert(&self, rid: &str, asked: Value) {
        self.pending_perm_meta
            .lock()
            .unwrap()
            .insert(rid.to_string(), asked);
    }

    fn pending_perm_take(&self, rid: &str) -> Option<tokio::sync::oneshot::Sender<String>> {
        self.pending_perm.lock().unwrap().remove(rid)
    }

    fn pending_perm_meta_take(&self, rid: &str) -> Option<Value> {
        self.pending_perm_meta.lock().unwrap().remove(rid)
    }

    fn pending_perm_meta_list(&self) -> Vec<Value> {
        self.pending_perm_meta
            .lock()
            .unwrap()
            .values()
            .cloned()
            .collect()
    }
}

impl RuntimeCache for Core {
    fn agent_take(&self, sid: &str, desired_key: &str) -> AgentSlot {
        let mut agents = self.agents.lock().unwrap();
        if let Some(rt) = agents.get(sid)
            && rt.model_key == desired_key
        {
            return AgentSlot::Hit(rt.clone());
        }
        AgentSlot::Miss(agents.remove(sid))
    }

    fn agent_insert(&self, sid: &str, rt: Arc<crate::agent::AgentRuntime>) {
        self.agents.lock().unwrap().insert(sid.to_string(), rt);
    }

    fn agent_root_token(&self, sid: &str) -> CancellationToken {
        let mut roots = self.agent_roots.lock().unwrap();
        roots.entry(sid.to_string()).or_default().clone()
    }

    fn running_insert(&self, sid: &str, token: CancellationToken) {
        self.running.lock().unwrap().insert(sid.to_string(), token);
    }

    fn running_token(&self, sid: &str) -> Option<CancellationToken> {
        self.running.lock().unwrap().get(sid).cloned()
    }

    fn running_cancel(&self, sid: &str) -> Option<bool> {
        let running = self.running.lock().unwrap();
        running.get(sid).map(|t| {
            t.cancel();
            true
        })
    }

    fn running_remove(&self, sid: &str) {
        self.running.lock().unwrap().remove(sid);
    }

    fn running_contains(&self, sid: &str) -> bool {
        self.running.lock().unwrap().contains_key(sid)
    }

    fn running_len(&self) -> usize {
        self.running.lock().unwrap().len()
    }

    fn running_cancel_all(&self) {
        let running = self.running.lock().unwrap();
        for (sid, t) in running.iter() {
            eprintln!("[direct] shutdown: cancel turn {sid}");
            t.cancel();
        }
    }

    fn agent_all(&self) -> Vec<Arc<crate::agent::AgentRuntime>> {
        self.agents.lock().unwrap().values().cloned().collect()
    }
}

impl SettingsView for Core {
    fn settings(&self) -> Config {
        self.settings
            .read()
            .unwrap_or_else(|e| e.into_inner())
            .clone()
    }

    fn reload_settings(&self) {
        let cur = self.settings();
        match crate::config::load(&|k| std::env::var(k).ok(), &cur.cwd, &cur.home) {
            Ok(next) => {
                *self.settings.write().unwrap_or_else(|e| e.into_inner()) = next;
            }
            Err(e) => eprintln!("[direct] 重新加载配置失败: {e}"),
        }
    }
}
