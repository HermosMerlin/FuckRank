# fuckRank

fuckRank 是一款 Windows 托盘工具。它把剪贴板里的题目发给兼容 OpenAI 的 Chat API，按题目类型提供键盘输入或托盘提示。

## 功能

- 全局热键 `Ctrl+Alt+G`：强制重置，取消当前任务并清空答案。
- 填空题由你选输入框，按一次 `F` 填一空，托盘数字显示剩余空数。
- 代码题答案自动模拟键盘输入；单选题、判断题只在托盘图标上显示答案。
- 可选的剪贴板监听：定时检查剪贴板，自动判断是不是题目并生成答案。
- 兼容 OpenAI Chat Completions（`/chat/completions`），启动时自动通过 `/models` 检查连接。
- 输出语言可配置（`answer_language`，默认 `C++`）。
- 可调打字延迟、抖动、长停顿、缩进模式和编辑器自动补全大括号处理。
- 强制重置会立即作废在途请求和输出。

## 便携版快速开始

在 [GitHub Releases](https://github.com/HermosMerlin/FuckRank/releases) 下载 Windows x64 便携版 `fuckRank.exe`。同名的 `.sha256` 文件用于核对下载完整性，运行时无需保留。

1. 将 `fuckRank.exe` 放在 Windows 10/11 上可写的文件夹里，双击即可启动。发布版不弹控制台，无需安装 Rust 或运行脚本。
2. 首次运行会在 EXE 旁生成 `config.json`。缺少连接信息时会自动打开“模型连接”。填写 API 地址、密钥和模型名称，按需检查监听与识别选项，点击“保存并重启”。
3. 更新版本时先从托盘退出，再替换 EXE。分发给他人时只发送 EXE，配置中可能包含两组明文密钥，日志也请留在本机。

**从旧版升级**：在仓库根目录运行 `build.bat`，然后双击根目录的 `fuckRank.exe`，即可沿用原配置和日志。原来指向 VBS 的快捷方式请改为直接指向这个 EXE。

## 控制面板

- 左键点击托盘图标或再次启动 EXE 打开面板。关闭窗口会返回托盘，未保存的修改在本次运行中保留。右键菜单提供模型连接、暂停服务、强制重置、查看日志和退出。
- **概览**显示当前生效的模型、输出模式和快捷键。面板打开期间暂停接题，强制重置仍然有效，关闭后恢复。手动暂停会保持到主动恢复或程序重启，后台健康检查继续运行。请求或打字时，请先结束任务或强制重置再打开面板。
- **模型连接**默认使用 DeepSeek，也可以选择自定义 OpenAI 兼容地址。输入密钥后自动获取模型列表，也可点击“刷新并测试”。切换服务商或更改地址时清空输入框中的密钥。只有自定义接口返回 404 或 405 时才允许手填模型 ID，此时无法确认密钥和模型权限。
- **输出设置**可选择语言、输入方式、缩进和括号处理。选择“按键替换输入”时，普通 A–Z 按键会被拦截，原字母不进入编辑器，每次输出一个答案字符。选择“全自动输入”时，答案就绪 2 秒后自动逐字输入完整代码，可调整输入间隔、抖动、停顿概率和时长。
- **监听与识别**可分别开关剪贴板自动判题和主屏 OCR。开启监听会将新复制的内容发给模型，OCR 热键会发送主屏截图。请按需开启。面板打开或手动暂停期间复制的内容不会在恢复时自动补发。
- **日志设置**显示 `runtime.log` 的大小，可一键清空或用记事本打开。选择日志级别会单独保存并立即生效，无需重启，不会保存其他页面的修改。
- 其他页面的“保存”只写入磁盘，“保存并重启”会重新启动程序并应用配置。“撤销修改”返回上次保存的值。配置文件损坏或已在外部修改时，面板会阻止覆盖。

## 从源码构建

需要 Rust MSVC 工具链、Visual Studio C++ 生成工具和 Windows SDK（含资源编译器 `rc.exe`）。

```bat
cargo build --release
```

也可以直接运行 `build.bat`。如果 `cargo` 不在 `PATH`，它会到 `%USERPROFILE%\.rustup\toolchains\*\bin` 下查找。

Cargo 产物为 `target\release\fuckRank.exe`，已嵌入多尺寸图标和 Cargo 包版本信息。`build.bat` 会额外把 EXE 复制到仓库根目录，不复制配置或日志。`run.bat` 会执行构建并启动根目录版本。

## 发布便携版

推送形如 `v0.4.0` 的版本标签时，[Windows 便携版工作流](https://github.com/HermosMerlin/FuckRank/actions/workflows/release.yml) 会核对 Cargo 包版本、运行测试、构建 Windows x64 程序，再把 `fuckRank.exe` 和 `fuckRank.exe.sha256` 上传到 GitHub Release。普通分支推送不会发布。

1. 确认 `Cargo.toml` 和 `Cargo.lock` 中的项目版本一致，且对应提交已推送到 `main`。
2. 在待发布的提交上创建并推送同版本标签。例如版本为 `0.4.0` 时，执行 `git tag v0.4.0` 和 `git push origin v0.4.0`。
3. 只想验证构建时，在 Actions 中选择 **Windows 便携版 → Run workflow**。手动运行只生成保留 7 天的构建产物，不创建标签或 Release。

## 配置

程序只读取 **EXE 所在目录** 的 `config.json`，与启动时的工作目录无关。直接运行 `target\release\fuckRank.exe` 时会使用 `target\release` 里的配置。文件不存在或为空白时会自动生成模板，手动修改配置文件后重启生效。若配置文件读取失败或 JSON 损坏，程序会保留原文件、记录错误日志并回退默认配置。`config.json` 已加入 `.gitignore`，不要提交。

```json
{
  "api_key": "",
  "base_url": "https://api.openai.com/v1",
  "model": "gpt-4o-mini",
  "answer_language": "C++",
  "typing_mode": "manual",
  "log_level": "error",
  "clipboard_watch_enabled": true
}
```

| 字段 | 默认值 | 说明 |
|---|---|---|
| `api_key` | `""` | API 密钥 |
| `base_url` | `https://api.deepseek.com` | 例如 `https://api.openai.com/v1` |
| `model` | `""` | 模型名 |
| `custom_languages` | `[]` | 自定义语言列表。内置 C、C++、Python 始终保留，添加或删除后保存生效 |
| `answer_language` | `"C++"` | 生成代码使用的语言；与题目要求冲突时以此为准 |
| `log_level` | `"error"` | 最低日志级别，可选 `error`、`warn`、`info`、`debug`、`trace`，选 `off` 关闭写入 |
| `typing_mode` | `"manual"` | 代码题用 `manual` 拦截 A–Z 并替换为答案字符，`auto` 无需按键、全自动输出。填空题始终等你按 `F` |
| `typing_delay_ms` | `300` | 字符之间的基础延迟 |
| `typing_jitter` | `true` | 是否启用随机抖动 |
| `typing_jitter_range_ms` | `100` | 抖动范围（± 毫秒） |
| `long_pause_enabled` | `true` | 换行时是否随机长停顿 |
| `long_pause_chance` | `0.3` | 长停顿触发概率 |
| `long_pause_min_ms` | `3000` | 长停顿下限 |
| `long_pause_max_ms` | `12000` | 长停顿上限 |
| `output_mode` | `"optimized"` | `optimized` 去掉每行前导空白，交给编辑器自动缩进；`raw` 原样输出 |
| `editor_auto_brace` | `true` | 输入 `{` 后删除编辑器自动补全的 `}` |
| `clipboard_watch_enabled` | `true` | 是否启用剪贴板监听 |
| `clipboard_watch_interval_ms` | `1500` | 剪贴板轮询间隔 |
| `ocr_enabled` | `true` | 是否启用 `Ctrl+Shift+V` 截屏 OCR 识题模式 |
| `ocr_base_url` | `"https://api.deepseek.com"` | DeepSeek 官方 OCR 接口地址 |
| `ocr_api_key` | `""` | OCR 专用 API Key；留空时复用 `api_key` |

## 使用

默认只记录错误。首次出现符合所选级别的事件时，程序才会在 EXE 旁创建 `runtime.log`，以英文逐行追加。选择 `warn` 会同时记录警告和错误，选择 `trace` 会记录所有级别。首次配置未完成属于警告。后台探活连续遇到同一故障时只记一次错误，后续重试详情可在 `debug` 级别查看。

日志不自动轮转或清理。升级会保留旧记录，点击“清空日志”会立即清除全部历史记录，之后仍可继续写入。可用记事本打开文件，或在程序目录用 PowerShell 运行 `Get-Content .\runtime.log -Encoding UTF8 -Tail 30 -Wait` 查看新记录。

程序只允许一个实例运行。重复启动会通知已有实例唤起面板，第二个进程随后退出。

### 快捷键

| 当前状态 | 按键 | 效果 |
|---|---|---|
| 任意状态 | `Ctrl+Alt+G` | 强制重置，清空答案并重新检测连接 |
| 就绪（需开启 `ocr_enabled`） | `Ctrl+Shift+V` | 截取主屏 → DeepSeek 官方 OCR → 提取当前题目 → 请求答案 |
| [填空题待命](#程序填空题)，托盘显示数字或 `+` | 单按 `F` | 向当前输入框发送一整空，等待你选择下一框 |
| 代码题手动输出 | `A`–`Z` | 每次输入一个字符 |
| 填空题待命或代码题手动输出 | `Esc` | 丢弃剩余内容，回到就绪 |

题目仅来自剪贴板自动监听和截屏 OCR。代码题答案返回后自动进入输出模式，`manual` 等待按键，`auto` 延迟 2 秒后逐字输入。单选题、判断题只更新托盘图标，不会点选或打字。多选题、E 选项或 5 个以上选项不生成答案。

托盘状态：灰 = IDLE 或手动暂停，黄 = REQUESTING，绿 = READY，蓝 = TYPING，红 = ERROR。悬停可查看状态。

### 程序填空题

1. 一次复制一道题。PTA 短题建议从题干框选到完整代码末尾，按 `Ctrl+C`。例如要填字符串时，代码里的空引号往往不足以确定答案。长题可以点代码块的「复制内容」，它会保留 `@@` 空位，但只复制代码。关闭监听后只能通过截屏识题。
2. 等托盘图标变成数字。数字是剩余空数，超过 99 显示 `+`。悬停可看总数、剩余数和下一空序号。先核对数量和页面是否一致。
3. 按题面顺序点好输入框，单按一次 `F` 填入这一空的全部内容。自行选择下一框，再按 `F`。长按不会连填。程序不会切换焦点、清空旧内容、按回车或提交。已有内容需要替换时，请先选中它。
4. 最后一空输出后自动退出填空模式。随时按 `Esc` 放弃余下答案，或按 `Ctrl+Alt+G` 终止。填空待命期间，其他复制内容会被忽略。

`F` 是全局按键，答案发往按键时的前台焦点。切换到其他工作前请先退出填空模式。托盘计数表示已发送的进度，程序无法确认网页是否接收了输入。

PTA 框选时，工具在本机用剪贴板 HTML 定位输入框，和纯文本比对后恢复空位。其他平台可用 `@@`、连续至少三个下划线，或带“填空”提示的空括号，例如 `填空：x = （ ），y = （ ）`。

#### 填空题常见问题

| 现象 | 处理方法 |
|---|---|
| 托盘提示代码未展开或无法定位空位 | 一次只框选一道完整题目。长代码可以点「复制内容」，需要题干或样例时先展开代码再一起框选。 |
| 托盘提示没有取得有效答案 | 每空只接受单行文本。答案数量不符、格式错误或含控制字符时，整题都不会输入。补全题干后重新复制或截屏重试。 |
| 托盘数字和页面空数对不上 | 先按 `Esc` 结束本轮，再检查复制范围和占位符。程序按题面顺序输出，不会检测哪些框已填过。 |

## 截屏 OCR 模式

开启 `ocr_enabled`（默认 `true`）时，在 `READY` 状态下按 `Ctrl+Shift+V` 会：

1. 在内存中截取主显示器画面并编码为 PNG（不写入临时文件，不碰剪贴板）；
2. 调用 DeepSeek 官方 OCR 接口（`{ocr_base_url}/v1/tools/ocr`）识别屏幕文字；
3. 将识别结果交给主对话模型筛选出当前正在作答的一道题目；
4. 直接走已有答题流程：代码题自动进入输出，填空题进入按 `F` 逐空填写，单选/判断题只更新托盘图标；无题时提示原因并回到 `READY`。

**快捷键提示**　只有在就绪时新按下 `Ctrl+Shift+V` 才会截屏并拦截前台的“纯文本粘贴”。其他状态下这组按键正常传给前台，按住 V 跨状态也不会补触发。要始终保留粘贴快捷键，可将 `ocr_enabled` 设为 `false`。

如果 OCR 服务返回错误或识别文字被截断，程序会停止本次请求，托盘提示原因。遇到截断时，可先隐藏无关窗口，让题目完整显示在主屏上，再重新截屏。

## 剪贴板监听

`clipboard_watch_enabled=true` 时，程序先把启动时的剪贴板内容记为基线、不处理，之后每隔 `clipboard_watch_interval_ms` 读取一次剪贴板：

1. 内容与上次相同则跳过；
2. 本地识别到填空题时，按顺序给空位编号，直接请求答案。其他内容交给模型判定题型（`[[YES:CODE]]` / `[[YES:SINGLE]]` / `[[YES:BOOL]]` / `[[YES:MULTI]]` / `[[NO]]`）；
3. `FILL` 逐空等待按键，`CODE` 自动进入代码输出，`SINGLE` / `BOOL` 只显示在托盘，其余忽略。

触发规则：

- 只处理**启动之后**新复制的题目；启动前就在剪贴板里的内容不会触发。
- 只在 READY 时处理新内容；检测到变化立刻进入 REQUESTING。
- REQUESTING / TYPING 期间复制的内容会被忽略并消费，不会排队。
- IDLE / ERROR 期间复制的内容会暂存，等回到 READY 后处理。

**剪贴板标记**：监听开启时，程序会在「健康检查完成」「答案输出完成」「强制回到 IDLE」三个时刻往剪贴板写入 `[[fuckRank-marker]] <时间戳>`。监听线程会把标记当作已见内容跳过，因此：

- 重新复制同一道题也能再次触发，适合对答案不满意时重新生成；
- 启动前复制的旧题目在健康检查完成后被标记隔离，不会在启动时被处理。

标记会覆盖剪贴板内容；关闭监听时不会写入标记。

**隐私**：开启监听后，剪贴板文本会发送到配置的 API 判定题目或请求答案。填空题只发送带编号的题目文本，不发送剪贴板 HTML。不希望自动发送时请关闭监听。

## 测试

```bat
cargo test
cargo clippy --all-targets
```

单元测试覆盖配置、答案解析、状态机、图标、提示词、打字逻辑和剪贴板判定；集成测试使用假 HTTP 客户端，不联网。另可在 Windows 桌面运行 `cargo test --lib gui::tests::panel_smoke -- --ignored`，用临时配置和本地模拟服务验证面板操作与连接测试。

## 实现要点

- 单实例互斥：启动时创建命名互斥锁，阻止多实例同时注册钩子。
- 主线程：`WH_KEYBOARD_LL` 钩子 + Windows 消息循环。
- 托盘线程：图标与菜单消息泵。
- 设置线程：首次打开时初始化 Slint 和 Winit 软件渲染后端，面板关闭时隐藏窗口。界面和 SVG 资源编译进 EXE。
- Worker 线程：channel 收任务；HTTP 请求和自动输出各自起临时线程。
- 健康检测线程：IDLE / ERROR 时请求 `/models` 探活，成功后把状态拉回 READY。
- 剪贴板监听线程：轮询、分类、投递任务。
- `AtomicU64` epoch 用于强制重置时作废在途请求和输出。
- 键盘模拟通过 `KEYBDINPUT.dwExtraInfo` 标记自身注入，钩子仅跳过本程序输出，外部虚拟键盘/远程输入仍可正常触发热键与手动打字。
- 换行通过 `VK_RETURN` 发送；`KEYEVENTF_UNICODE` 的 `\n` 在多数编辑器里不会换行。

## 目录

```text
src/
├── main.rs / lib.rs
├── config.rs            配置加载与迁移
├── logging.rs           文件日志与密钥遮盖
├── gui.rs               Slint 面板、配置校验与连接测试
├── http.rs              HTTP 传输与错误信息处理
├── question_client.rs   题目客户端，共用配置与连接池
├── question_client/
│   ├── chat.rs          题目提取、分类、作答与探活
│   ├── ocr.rs           图片上传、识别结果校验与标记清理
│   └── test_support.rs  离线测试用的模拟客户端
├── answer.rs            答案标记解析
├── state.rs             状态机
├── icon.rs              托盘图标绘制
├── typer.rs             键盘模拟
├── clipboard.rs         剪贴板读写与标记
├── pta.rs               从浏览器选区还原程序填空位置
├── screenshot.rs        主屏截图与内存 PNG 编码
├── clipboard_watch.rs   剪贴板监听
├── hotkey.rs            全局热键
├── tray.rs              托盘
├── worker.rs            业务线程
├── app.rs               线程编排与健康检查
└── tasks.rs             线程间消息
ui/
├── settings.slint       设置面板布局
└── icons/               界面图标
tests/
├── clipboard_feature.rs 监听链路端到端
├── ocr_feature.rs       截屏 OCR 链路端到端
└── output_control.rs    输出终止与标记保护
```

## 待办与演进计划

### 近期（Phase B 稳定性与体验）

- 事件驱动剪贴板（`WM_CLIPBOARDUPDATE` + `GetClipboardSequenceNumber()`）替代轮询与 `write_marker` 覆写，并修复 `held` 清理与同轮双派发竞态；增加本地预过滤（长度/凭据/防自触发）。
- 在途 HTTP 请求支持 `epoch` 主动取消（中断退避与重试）。
- 剪贴板自动检查合并单次分类作答，并支持 SSE 流式输出（边收边打、降低体感延迟与长文本超时风险）。
- 窗口焦点保护（Focus Guard，切窗自动暂停、回窗续打）、手动模式暂停/回退与最近答案缓存。
- 编辑器与语言适配矩阵（Python 等缩进敏感语言保留相对缩进、`{`/`(`/`[`/`"`/`'` 自动配对策略与补全浮窗防护）。
- 优化 `looks_like_*` 启发式，降低代码题误杀与英文/括号选项漏判。
- `config.json` 热重载；托盘线程与健康检测线程改为事件驱动，优化 HiDPI 图标与判断题间距。

### 暂缓 / 远期（按需再评估）

- 多选题支持、多模型/多供应商分级路由与 Failover、剪贴板截图/OCR 多模态输入、题面+模板代码函数补全上下文、`--doctor` 自检命令。

## License

MIT
