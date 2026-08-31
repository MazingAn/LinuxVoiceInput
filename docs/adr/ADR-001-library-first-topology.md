# ADR-001 库优先拓扑与三级开放 Provider

状态：已接受（2026-08-31）

## 背景

本项目定位为开源桌面听写工具。用户明确的架构驱动力：**开放性——必须让第三方能用自己选择的模型**，因此接口隔离不够，还需要协议级的开放。同时推理层是 FFI 调用 native 库（sherpa-onnx / CUDA），native 层崩溃会带崩所在进程。

## 决策

1. 全部领域逻辑位于不依赖 GUI 的库 crate `lvi-core`；GUI、CLI 只是薄壳。
2. 识别能力以 `AsrProvider` trait 为唯一边界，实现分三级，**三级等价**：
   - **L0 进程内插件**：编译进二进制的实现（SenseVoice、进程内 Qwen3-ASR）；
   - **L1 本机 sidecar**：独立进程经 Unix socket 按统一协议通信（协议暂缓定义，见 ADR-002）；
   - **L2 网络端点**：HTTP OpenAI 兼容服务（vLLM、第三方）。
3. 首个发布形态为单进程（L0 直连），但 core 内部一切跨 provider 的调用按"消息可序列化"设计——保证迁移到 L1 子进程隔离时只换传输层，不改领域逻辑。

## 被否决的备选项

- **B 直接 daemon+推理子进程**：崩溃隔离最彻底，但第一天就付 IPC 与进程生命周期管理的税；FFI 崩溃是概率事件，先留退路不先付成本。
- **A 纯单进程不考虑隔离**：出活最快，但违背开放性驱动力，且 FFI 崩溃会带崩录音中的 GUI。

## 后果

- 正面：core 可 headless 全覆盖测试；将来做 fcitx5 前端可直接复用 core；第三方接入面清晰。
- 负面：要求持续的模块纪律（core 禁止依赖 UI 类型、禁止把 tokio 句柄外泄到公共 API），需要在 CI 与 review 中守护。

## 验证方式

- `cargo tree` 检查 `lvi-core` 无 GUI 依赖；
- 存在只用 core 构建的 headless 测试二进制；
- L2 provider 仅靠配置文件即可接入并完成一次识别（集成测试）。

## 增补（2026-08-31，终审 P0-2）

core 的公共请求/响应类型（`TranscribeRequest` / `TranscribeResult` / `ContextSignal` / provider 描述与健康报告）自第一天起 derive `serde::{Serialize, Deserialize}`——L1 sidecar 协议化时的廉价保险，避免届时返工公共类型。
