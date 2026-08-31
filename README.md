# LinuxVoiceInput

Linux 下现代化的本地语音听写工具（Rust）。全局热键说话、识别文本直接上屏，上下文感知对标豆包语音输入，全部本地运行、零外联（可选自建 L2 端点除外）。

> 当前状态：**设计阶段完成（终审通过，P0 全部闭环），实施未开始**。全部设计决策见 `docs/adr/`。
> 定位：个人工具优先——中文 UI 与文档先行，用稳后再国际化推向社区。

## 实施路线（已定）

- **第 0 步（spike，CPU 先行）✅ 已完成（2026-08-31）**：SenseVoice int8 纯 CPU 实测通过——模型加载 0.51s，5.59s 音频识别 0.099s（RTF 0.099），标点/ITN 正常；`crates/lvi-spike` 为验证代码
- **第 0.5 步（Qwen3-ASR 实测）✅ CPU 部分完成（2026-08-31）**：Qwen3-ASR 0.6B int8 纯 CPU 实测通过——加载 1.9s，RTF 0.15~0.20，绕口令/粤语/中英混合质量显著优于 SenseVoice；**hotwords 词表通道实测生效**（Rust 绑定有 `hotwords` 字段、无自然语言 context 字段 → L0 双模式输出，见 ADR-002 增补）；GPU/CUDA 接线延至一期（构建已验证可行，剩 Rust 侧动态库接线与运行时依赖）
- **一期（进行中）**：
  - 增量1 ✅ headless 伪流式管线（`lvi dictate`，见提交 aa668df）
  - 增量2 ✅ `lvi live` 可上手测试模式：全局热键（Ctrl+Alt+Space，Toggle）+ 草稿实时注入 + 回车提交整体优化替换。**麦克风采集走 cpal 库路线（ADR-003/011）**，构建前需一次系统依赖：
    ```
    sudo apt install -y libasound2-dev pkg-config
    cargo build --release --features mic
    ./target/release/lvi live
    ```
  - 待做：热区 L1、悬浮窗/托盘三态、VAD 长语音调参
- **二期**：L2 冷库 + fastembed + 分区 + `.lvi/` 项目上下文 + A/B 评估；真流式（Qwen3-ASR streaming）

## 环境要求（当前设计目标机）

X11 + GNOME（托盘需 AppIndicator 扩展）、PipeWire、NVIDIA GPU（可选，CPU 可完整运行）、Rust stable。

## 许可

代码：Apache-2.0（见 [LICENSE](LICENSE)）。模型权重适用各自独立许可，商用义务见 [NOTICE](NOTICE)。

## 核心特性（设计）

- **交互主路径**（ADR-012）：热键开始，一边说话一边出字（流式草稿），说完按回车，整体优化（全音频重识别 + 上下文 + LLM 纠正）替换草稿；ESC 取消
- **双引擎识别**：Qwen3-ASR（LLM 解码，中文 CER ~2.9%，context 注入）+ SenseVoice（CPU 实时兜底），经 `AsrProvider` 端口三级开放（进程内插件 / 本机 sidecar / OpenAI 兼容端点）
- **热区上下文系统**：L0 注入窗口 / L1 热区缓存 / L2 冷库（sqlite-vec）三层，时间衰减×频次+主题相关度评分，会话主题向量漂移检测
- **分层分区**：全局区 / App 域 / 题区配额混合；项目级 `.lvi/` 上下文文件；纠错回灌（越用越准）
- **平台端口抽象**：ContextSource / HotkeySource / TextInjector / AudioInput / TrayFront 五端口，X11 适配器先行
- **隐私**：无遥测、无云端依赖，知识库与历史全本地

## 文档地图

按项目流程组织的全部文档见 [docs/README.md](docs/README.md)。要点：12 份 ADR（设计决策）、4 页架构图、终审报告（P0 已闭环）、设计对话实录（史料/播客素材）。

## 实施路线（待启动）

- **第 0 步（spike）**：验证 sherpa-onnx 跑 SenseVoice + Qwen3-ASR 的 context 参数与真实延迟；不满足则切换 vLLM 备选路线——结果决定 asr 层最终形态
- 一期：core 骨架 + 热键/悬浮窗/托盘/采集/VAD/文本注入 + 热区 L1 + 静态热词表
- 二期：L2 冷库 + fastembed + 分区 + 项目上下文文件 + A/B 评估

## 环境要求（当前设计目标机）

X11 + GNOME（托盘需 AppIndicator 扩展）、PipeWire、NVIDIA GPU（可选，CPU 可完整运行）、Rust stable。
