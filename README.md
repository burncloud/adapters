# BurnCloud 文本协议适配

本地纯 Rust 库。只转换单次非流式文本请求和完整响应。没有网络、鉴权、渠道注册或资金操作，未接入 Router。测试数据由本地构造，用于验证明确列出的字段子集。没有供应商契约原件或真实上游回执，无法据此认定任一厂商已接通。

在已配置离线依赖的本目录执行以下命令。

```bash
cargo test --locked --offline --all-targets
cargo fmt --all -- --check
bash ../ci/scripts/run-clippy.sh .
python3 ../ci/scripts/check-comments.py .
bash ../ci/scripts/check-unsafe.sh .
```

## 使用边界

接入方先完成权限、精确模型版本、能力、限额和价格审核。调用 Prepared::new 并显式选择方言、公开别名、固定上游型号与最大输出量。将 suffix 附加在受信任的版本化 API 根路径下。由调用方独立处理 HTTPS、版本头、凭证、请求和计费。禁止记录 body 和响应正文。用原 Prepared 的 finish 解析一次 HTTP 结果，Completion 提供 chat 和独立的 usage。

仅接受 model、max_tokens、messages 与可选的 stream=false。首条可为 system，之后 user 与 assistant 交替，末条必须为 user。内容须为非空字符串。模型标识仅允许以英数开头的 ASCII 英数、点、短横线与下划线。请求最多 64 KiB、128 条消息。拒绝额外字段、工具、多模态、流式、多候选、非文本计费、超额输出和与固定型号不符的响应。

| 显式方言 | 局部格式 | 用量约束 |
|---|---|---|
| Claude | messages，独立 system，单文本块，end_turn 或 max_tokens | 普通输入和缓存读取分别上报，缓存创建必须明确为零 |
| Gemini | models/固定型号:generateContent，systemInstruction，model 角色，STOP 或 MAX_TOKENS | promptTokenCount 含缓存，须有 cachedContentTokenCount，拒绝非零思考量 |
| DeepSeek | chat/completions，单文本 choice，stop 或 length | prompt_cache_hit_tokens 与 prompt_cache_miss_tokens 之和必须等于 prompt_tokens |
| GlmChat、QwenChat、Compatible | 仅显式选择兼容 Chat Completions 的端点，三者共用同一字段契约 | 必须有 prompt_tokens_details.cached_tokens，拒绝非零音频、推理和预测明细 |

完整字段形状见 tests/wire.rs。先用强类型解析拒绝重复字段，再核对原始 JSON 的对象与数组形状，禁止按位置数组替代对象。缺少缓存计数、额外收费项、未知字段、分项超出 PostgreSQL BIGINT 或总计溢出 u64 都会失败。兼容文本格式下只有明确约定不计额外项时才能使用省略音频、推理及预测明细的子集。输出保留响应标识、公开模型、文本、结束原因和三类用量。只有原格式包含创建时间时才透传该时间。

非 200 状态原样返回。只在未下发响应头时允许上层考虑连接失败、超时、429 与 5xx 的渠道切换。库本身不重试。对 200 但无法核定的结果，接入方应保留原请求和资金冻结并进入对账，禁止按零费用释放或重发。此库不实现账务处理。
