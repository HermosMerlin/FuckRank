# fuckRank — Rust 重写版

分支：`feat/rust-rewrite`

这个分支是**替换式重写**：仓库根目录就是 Rust 工程，Python 实现只保留在 `main` 分支。
切到 `feat/rust-rewrite` 时看到的是纯 Rust 代码，不会再和 Python 目录并存。

- `main`：原 Python 版本（仅保留在 `main`）
- `feat/rust-rewrite`：Rust 工程（`Cargo.toml`、`src/*.rs`、Rust 版 `run.bat`）
- 根目录 `config.json` 两个分支共用（已 gitignore）

---

## 1. 功能对齐

| Python（main） | Rust（本分支） | 说明 |
|---|---|---|
| `core.Config` | `config::Config` | 缺文件 / 空文件 / 坏 JSON 自动重建模板；旧配置自动补新字段 |
| `Answer` / `AnswerKind` / `parse_answer` | `answer::*` | `[[CHOICE:A]]`、`[[BOOL:T/F]]`、`[[CODE]]`、`[[UNSUPPORTED]]`、全角/大小写 |
| `State` / `StateMachine` | `state::*` | IDLE/REQUESTING/READY/TYPING/ERROR 与全部合法流转 |
| `IconRenderer` | `icon::*` | 16×16 RGBA 云朵、状态点、四选一答案行、判断两点 |
| `AIClient` | `ai::*` | 兼容 OpenAI 的 `/chat/completions`、`/models` 健康检测、K&R/优化模式、围栏清洗、大括号平衡、重试 |
| `Typer` | `typer::*` | `SendInput` 逐字输出、随机抖动、智能停顿、`{` 后删自动补全、强制/恢复英文布局、可取消 |
| `safe_paste` | `clipboard::*` | 剪贴板读取 + 指数退避重试 |
| `TrayManager` | `tray::*` | 托盘图标 / tooltip / 右键菜单（强制重置、退出） |
| `Worker` | `worker::*` | 热键决策、请求、自动输出、手动模式、强制重置、epoch 失效 |
| `HotkeyManager` | `hotkey::*` | `WH_KEYBOARD_LL`、Ctrl+Alt+G、手动模式拦截 a–z / ESC、注入事件放行 |
| `App` | `app::*` | 线程编排、健康检测、信号/退出 |
| —— | `clipboard_watch::*` | **新增：剪贴板定时监听** |

与原版一致的关键行为：

- 代码题：收到答案后**自动开始模拟输出**（不用再按一次热键确认）；输出中再按热键即可终止并回到 IDLE
- 单选/判断题：只在托盘显示答案，**绝不**自动点选或打字；第二次热键是重新请求
- 多选 / E 选项 / 5 个以上选项：软失败，保持 READY，不输出
- 强制重置：递增 epoch，作废在途请求/输出，回到 IDLE，健康检测自动拉回 READY
- 健康检测线程检测成功后**不退出**，持续负责 IDLE → READY

### 输出答案语言（`answer_language`）

`config.json` 中只保留 `answer_language` 作为提示词相关设置，默认 `"C++"`，可设为 `"C"`、`"C++"`、`"Python"`、`"Java"` 等：

```json
{
  "answer_language": "C++"
}
```

提示词是内置的：只让模型“解答题目、直接输出答案”，语言段用 `answer_language` 填充；如果题目示例中的代码语言，或题目要求使用的语言，与配置不同，**一律以 `answer_language` 为准**。

---

## 2. 新增功能：剪贴板定时监听

每隔固定时间读取一次剪贴板：

1. 与上次内容比较，**只有变化才继续**；
2. 调用 LLM 判定「是否为需要作答的题目 + 题型」；
3. 判定通过后生成答案：程序题会**自动开始模拟输出**（`typing_mode` 为 `manual` 时进入逐字待命），
   不想要输出就按热键终止；选择题/判断题只在托盘显示，不打字。

### 配置（根目录 `config.json`）

```json
{
  "clipboard_watch_enabled": true,
  "clipboard_watch_interval_ms": 1500,
  "clipboard_watch_process_existing": true
}
```

- `clipboard_watch_enabled`：功能开关，默认 `true`
- `clipboard_watch_interval_ms`：轮询间隔（毫秒），默认 `1500`，最小按 100ms 运行
- `clipboard_watch_process_existing`：启动时是否立即检查剪贴板现有内容，默认 `true`。
  这样你“先复制题目、再启动程序”也能触发；设为 `false` 则只监听启动后的新变化。

> 如果已有旧版 `config.json`，程序启动时会自动把这三个字段补进去并写回（保留你原有的所有配置）。
> 启用后，剪贴板变化会发送给模型做一次分类；如果不希望任何剪贴板内容进入模型，请把
> `clipboard_watch_enabled` 设为 `false`。

### 判定与触发规则

- **只有 READY（绿色）时复制的新内容才送去判定**。检测到变化后会立即进入 REQUESTING（黄色），再让模型判定题型；判定为 `NO` / 多选 / 失败时回到 READY。
- **REQUESTING / TYPING 期间复制的内容直接忽略，不排队**。避免答案还没返回、或还在输出时，被下一次复制触发的新请求覆盖掉当前答案。
- IDLE / ERROR 期间复制的内容会暂存，等状态恢复 READY 后再处理（覆盖“先复制、再启动”的场景）。
- 分类器输出：`[[YES:CODE]]` / `[[YES:SINGLE]]` / `[[YES:BOOL]]` / `[[YES:MULTI]]` / `[[NO]]`
- 只有 `CODE` / `SINGLE` / `BOOL` 会继续生成答案
- `MULTI`、`NO`、分类失败：不生成答案，托盘恢复绿色
- `clipboard_watch_process_existing=true` 时，启动后会先检查一次当前剪贴板
- 手动热键处理过的内容会同步标记为「已见」，不会重复触发
- 关键日志（`runtime.log`）：`检测到剪贴板更新`、`忽略本次复制，不排队`、`暂存，就绪后处理`、`自动检查剪贴板`、`题目判定为 ...`、`读取剪贴板失败`

### 剪贴板标记（控制“什么才算新复制”）

监听开启时，程序会在以下时刻往剪贴板写入一个标记（`[[fuckRank-marker]] <毫秒时间戳>`）：

| 时刻 | 作用 |
|---|---|
| API 健康检查完成、进入 READY | 启动后清掉“启动前复制的内容”，只认之后的复制 |
| 代码答案输出完成（自动 / 手动） | 答案已给出，再复制同一道题可重新抽卡 |
| 输出被热键终止 / 托盘强制重置为空闲 | 作废当前输出后，同样可以复制同一道题重来 |

监听线程识别到标记时只把它记为“已见内容”，**不会**送去模型判定。因此：

- 启动前复制的题目不会被当成启动后的新动作（配合 `clipboard_watch_process_existing=false`）；
- 对答案不满意时，重新复制**同一道题**也会触发，因为中间隔了一个标记。

> 标记只在 `clipboard_watch_enabled=true` 时写入；关闭监听不会改动你的剪贴板。

---

## 3. 编译

需要 Windows + Rust（MSVC toolchain 或可用的链接器）。

```bat
cargo build --release
```

产物：`target\release\fuckRank.exe`（单文件，无运行时依赖）。

如果 `cargo` 不在 PATH，但本机已有 toolchain，可使用：

```bat
build.bat
```

它会自动在 `%USERPROFILE%\.rustup\toolchains\*\bin` 下寻找 `cargo`。

## 4. 运行

```bat
run.bat            :: 前台运行，看日志
start-hidden.vbs   :: 无窗口后台运行，日志写入 runtime.log
```

或直接：

```bat
cargo run --release
```

配置读的是**当前工作目录**下的 `config.json`；脚本都会把工作目录切到仓库根目录。

## 5. 测试

```bat
cargo test
```

覆盖：

- 配置默认值 / 坏文件重建 / 新字段迁移
- 答案解析（代码、单选、判断、多选、全角、大小写、无标记软失败）
- 状态机全部合法/非法流转与回调
- 图标像素：四选一位置、判断左右、状态点、答案行只在 READY
- AI：请求体、协议最后一条、围栏清洗、大括号平衡、重试、健康检测、分类解析
- 键盘输出：optimized 去行首缩进 / raw 保留缩进
- 热键：Ctrl+Alt+G、手动模式 a–z/ESC 拦截、注入事件与自动模式放行
- 手动模式逐字推进（含多字节字符）
- 剪贴板监听：变化检测、重复内容只触发一次、读取失败带原因
- 状态决策：READY 才触发；REQUESTING/TYPING 期间复制被忽略且不排队；IDLE/ERROR 暂存到就绪
- 启动处理现有内容 / 只监听新变化
- **端到端**：自动检查立即进入 REQUESTING → 判定为代码题 → 生成答案 → 缓存并回到 READY；判定 `NO` / 多选 → 不生成答案并回到 READY

## 6. 线程模型

```
主线程        WH_KEYBOARD_LL 钩子 + Windows 消息循环（必须主线程）
托盘线程      TrayIcon 创建 + 消息泵 + 菜单事件
Worker 线程   channel 收任务；HTTP / 自动输出各自 spawn 临时线程
健康检测线程  IDLE/ERROR 时检测 /models
监听线程      定时读取剪贴板 → 分类 → 投递 Request
```

- 钩子回调只做判定和 `send`，绝不阻塞
- 所有共享状态用 `Arc<Mutex<_>>` / `crossbeam-channel`
- 强制重置通过 `AtomicU64` epoch 让在途请求/输出失效

## 7. 目录

```
.
├── Cargo.toml / Cargo.lock
├── build.bat / run.bat / start-hidden.vbs
├── src/
│   ├── main.rs / lib.rs
│   ├── config.rs / answer.rs / state.rs / icon.rs
│   ├── ai.rs / typer.rs / clipboard.rs
│   ├── tray.rs / hotkey.rs / worker.rs / app.rs
│   ├── tasks.rs              # 线程间消息
│   └── clipboard_watch.rs    # 新增功能
└── tests/
    └── clipboard_feature.rs  # 端到端
```
