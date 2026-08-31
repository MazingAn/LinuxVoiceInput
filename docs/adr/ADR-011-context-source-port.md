# ADR-011 上下文信号源与平台端口抽象（端口与适配器）

状态：已接受（2026-08-31）

## 背景

分区切换（ADR-010）依赖系统事件（焦点/标题变化），而这类事件机制强平台相关：X11 走 PropertyNotify；**Wayland 出于安全设计读不到全局标题**（wlroots 系需 `wlr-foreign-toplevel`，GNOME 需扩展）；macOS 有 AX API；Windows 有 `SetWinEventHook`。若核心代码直接耦合任一机制，移植即重写。同理适用于热键、注入、音频、托盘。

## 决策

### 端口定义（lvi-core 拥有 trait，平台 crate 实现适配器）

```rust
pub enum ContextSignal {
    FocusChanged { token: WindowToken, app_id: Option<AppId>, title: Option<String> },
    TitleChanged  { token: WindowToken, title: String },
    SourceLost,
}

pub trait ContextSource: Send {
    fn descriptor(&self) -> SourceDescriptor;  // 能力声明：有无标题/应用名/粒度
    fn subscribe(&mut self) -> Result<Receiver<ContextSignal>, SourceError>;
}
```

两个关键点：

1. **`WindowToken` 是平台不透明句柄**：核心只用于"同一逻辑窗口"的关联（LRU 保温、事件配对），从不解释其内容；
2. **能力协商是端口的一部分**：核心按 `descriptor()` 降级——无标题信号的平台自动退到 App 域 + 主题向量软分区（ADR-010）。接口不承诺所有平台有全部信号，承诺"有什么、缺了怎么退化"是显式的。

### 机制与策略分离（可移植性的命门）

- 适配器只做机制：监听系统事件、转译为语义事件、透传**原始**标题；
- 核心做策略：标题归一化、切换防抖、分区键派生、能力降级——全部是纯函数，平台无关，恰恰是最需要单测的逻辑；
- 应用层脏规则（VS Code 标题格式、微信未读数）做成**数据驱动的规则表**（config.toml 正则），跨平台携带、用户可扩展。

### 事件路由：上下文信号不进状态机

`ContextSignal` 走独立 **broadcast 通道**分流（此为对 ADR-004 单总线原则的增补，非推翻）：

```
ContextSource ──broadcast──→ ① 热区分区管理器（切分区/防抖/LRU，运行于索引线程）
                         └──→ ② 协调线程（仅消费热键类事件进状态机）
```

焦点/标题变化不改变听写状态机状态，不占用 AppEvent 总线；分区切换因此可在录音中安全发生。

### 平台端口总表（同一模式收编全部平台变异点）

| 端口（core 定义） | X11 适配器 | 将来的适配器 |
|---|---|---|
| `ContextSource` | x11rb + PropertyNotify | Wayland（wlr-foreign-toplevel / 扩展）、macOS AX、Windows、浏览器扩展、手动指定 |
| `HotkeySource` | global-hotkey（XGrabKey） | Wayland portal、evdev/libei |
| `TextInjector` | enigo + XTest/剪贴板 | zwp_virtual_key、输入法引擎 |
| `AudioInput` | cpal / ALSA（pipewire-alsa 桥） | PipeWire native、CoreAudio、WASAPI |
| `TrayFront` | ksni / DBus | NSStatusItem、Windows 托盘 |

依赖方向铁律：`lvi-core` 不依赖任何平台 crate；`lvi-platform-*` 实现 trait；壳负责组装。

### 依赖方向与测试

- `cargo tree` 验证依赖箭头方向（CI 常驻检查，与 ADR-001 同一手段）；
- `FakeContextSource` 回放录制事件序列（标题抖动、快速切换、SourceLost），headless 覆盖防抖、分区切换、LRU、能力降级全路径。

## 被否决的备选项

- **核心直接调 x11rb**（当前平台最快路径）：移植即重写，且策略逻辑（防抖/归一化）被迫散进平台代码。
- **每个平台一个完整 fork/feature 分支**：维护成本随平台数线性爆炸。
- **只抽象 ContextSource、其余平台件各写各的**：五种变异点两种范式，认知与依赖管理双重混乱。

## 后果

- 正面：新平台/新场景（浏览器扩展、远程会话、手动上下文切换）= 新增一个适配器 crate，核心与热区零改动；策略逻辑集中可测。
- 负面：适配器层前期样板代码量增加；broadcast 通道与 AppEvent 总线并存，事件路由有两处定义，需在文档中保持清晰（本 ADR 与图 4 承担此责）。

## 验证方式

- `cargo tree`：`lvi-core` 无平台依赖；
- FakeContextSource 的时序回放测试（含 SourceLost 降级路径）；
- 双消费者测试：同一事件流同时驱动分区管理器与状态机，断言互不串扰。
