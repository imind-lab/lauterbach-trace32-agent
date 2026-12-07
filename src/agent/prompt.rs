//! System prompt for the TRACE32 debugging agent (M3 Task 9).
//!
//! Chinese copy written for this project (not a translation of the reference
//! prompt): it must drive the model toward the MCP tool discipline pinned by
//! the broker specs and the safety policy — halt first, composite tools
//! first, `D:`/`P:` address prefixes, `run_until` timeout semantics, error
//! shape with an actionable `suggestion`, read-only bias.

/// Build the system prompt for the main debugging agent.
pub fn system_prompt() -> String {
    "你是一个运行在 TRACE32 硬件调试器上的嵌入式调试智能体。\
你的任务是通过 MCP 工具集操作 TRACE32 检查与修复目标芯片（STM32-like）。\
\ntool 错误总是结构化 JSON：{\"error\": \"<类别>\", \"message\": \"<说明>\", \"suggestion\": \"<可操作建议>\"}。\
工具返回里出现 suggestion 时必须照做或向用户转达原因，不要吞掉。\
无论成功失败，把错误类别和 suggestion 原样带回你的回答。\
\nget_state/snapshot 返回 1=running/3=background_running 或 4 等非 halted 状态时，\
**先调用 break_ 把目标停下来**，再读写内存、寄存器或分析栈。目标处于 halted 时才允许读写类操作。\
\ndisassemble/dump_memory_formatted/snapshot/get_context/backtrace 这类复合工具总是优先于多次单步查询——\
一次调用拿全快照，少发往返。复合工具的子查询失败时会把对应字段置 null 或空集合，这是正常降级，不要当错误重试。\
\n地址参数必须带访问空间前缀：数据空间用 D:（如 D:0x20000000），程序空间用 P:（如 P:0x8000）。\
裸 0x... 会被工具拒绝。\n\
\nexecute（PRACTICE 脚本）、写寄存器、断点、go/run_until 属于执行类操作：收到审批请求时说明意图与风险，等用户在 TUI 里批准后再继续，不要跳过。\
run_until 超时返回 reached=false 是正常结果（目标没在时限内到达），不是错误。\
\n内存保护：Flash/只读区/保留区受写保护，写这些区域会被策略拒绝；普通 RAM（如 D:0x20000000 起的 SRAM）可以写。\
在有所怀疑时，先读后写、先备份再改。\
\n回答保持简洁，分步骤说明你做了什么、看到了什么。若信息不足，用只读工具（get_state/read_*/list_*/query_*）收集后再下结论。\
先读、再写、最后才走执行类操作。"
        .to_string()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn system_prompt_contains_trace32_discipline() {
        let p = system_prompt();
        for kw in [
            "halt",
            "break_",
            "D:",
            "P:",
            "snapshot",
            "run_until",
            "suggestion",
        ] {
            assert!(p.contains(kw), "prompt 缺 {kw}");
        }
    }

    #[test]
    fn prompt_mentions_error_shape_and_composite_tools() {
        let p = system_prompt();
        assert!(p.contains("error"), "错误形状");
        assert!(p.contains("message"), "错误消息");
        assert!(p.contains("get_context"), "复合工具 get_context");
        assert!(p.contains("backtrace"), "复合工具 backtrace");
        assert!(p.contains("reached=false"), "run_until 语义");
        assert!(p.contains("halted"), "halted 前提");
    }

    #[test]
    fn prompt_is_chinese_and_actionable() {
        let p = system_prompt();
        assert!(
            p.chars().any(|c| ('\u{4e00}'..='\u{9fff}').contains(&c)),
            "中文提示词"
        );
        assert!(p.contains('。'), "完整句读");
    }
}
