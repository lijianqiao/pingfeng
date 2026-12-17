# AGENTS.md · 屏风（Pingfeng）

给在本仓库里干活的 AI 编码助手和协作者看的约定。先读这份，再动代码。

## 项目是什么

屏风是 Windows 托盘隐私小工具：按一下老板键（Ctrl+Alt+H），把隐藏名单里的程序窗口、消息弹窗、系统通知横幅、标题命中关键词的窗口藏起来，静音名单程序、暂停正在播放的音视频；再按一下原样恢复。另有双击中键、离开电脑、共享屏幕时自动清场几种触发方式（2026-12-16 起定位改为老板键为主，见系统设计「概述」）。

- 平台：Windows 10 2004+ / Windows 11，x64。
- 语言：Rust（edition 2024），单 crate，产物是一个 exe。
- 界面（v0.3 起）：Win32 + Direct2D / DirectWrite / DirectComposition 自绘。**不要引入** Slint、Tauri、Electron、WebView、egui 等框架，内存和 CPU 占用是硬指标。
- 规格以 `docs/屏风 系统设计.md` 为准，改行为前先对照它；实现和它冲突时先问项目所有者，或先改文档。原型包（界面、视觉、验收用例）只在本地，不入库。

## 当前进度

里程碑从 2026-12-17 起改叫 M1、M2……，发布版本号用 semver（vX.Y.Z），见系统设计「里程碑与风险 · 编号」。

| 里程碑 | 内容 | 状态 |
|---|---|---|
| M1（v0.1） | 核心：共享检测、隐藏/放行/恢复、静音、恢复日志、系统通知横幅 | 完成 |
| — | 原 v0.2 并入 M2 | |
| M2（v0.3） | 托盘 + Direct2D 界面（托盘弹窗、设置、首次引导、关于）和配套功能；第 4 阶段按新定位调整，第 5 阶段新触发方式和暂停播放，第 6 阶段托盘图标（见系统设计「里程碑」） | 完成 |
| M3（v1.1） | 腾讯会议、企业微信会议规则；标题关键词对所有程序生效；系统通知横幅可只藏勾选的程序；NSIS 安装包和便携版（不签名）；三折屏风图标；发布 v0.1.0 | 完成 |
| M4（打磨） | 打磨方案第 1–4 期：执行器、看门狗、逃生口、性能、瘦身、回放测试、CI、排查包等；发布 v0.1.1 | 完成 |
| M5（原 v1.0） | 冒烟清单全部打勾、8 小时长时间运行 | |

## 目录

```
build.rs              把 assets/pingfeng.manifest 嵌进 exe（MSVC）
installer/            NSIS 安装包脚本（pingfeng.nsi）、便携版使用说明（portable-readme.txt）
examples/             验证程序和性能基准（examples/common/ 是它们共用的 Win32 小工具）
scripts/              package.ps1：编译发布版，打安装包和便携版 zip
assets/               manifest、exe 图标 pingfeng.ico（cargo run --example make_icon 生成）和 pingfeng.rc
rules/default.json    默认识别规则，编译进 exe；可被 %LOCALAPPDATA%\Pingfeng\rules.json 覆盖
src/
  main.rs             入口：日志、单实例、启动恢复、起线程、收尾
  logging.rs          tracing：控制台 + %LOCALAPPDATA%\Pingfeng\logs\ 按天滚动
  core/               状态机（machine.rs，纯逻辑可单测）+ core 线程（runtime.rs）+ 线程间共享状态
  detector/           钩子线程：WinEvent 钩子、共享信号识别、鼠标意图（点任务栏/托盘）
  guard/              窗口：枚举、记录位置、隐藏、恢复、快路径判断（放行/重新隐藏）
  muter/              音频线程：Core Audio 按进程静音/恢复
  restorer/           崩溃恢复：读恢复日志，逆序恢复窗口和声音
  store/              路径、规则、恢复日志读写
  ui/                 消息循环、热键、托盘和所有自绘窗口（v0.3）
  win/                Win32 小工具：窗口信息、进程识别、单实例锁、时钟
```

## 线程模型（必须遵守）

四个线程，只通过 crossbeam channel 和 `core::Shared` 里的原子量通信：

1. **主线程（ui）**：Win32 消息循环、托盘、自绘窗口、全局热键（老板键 Ctrl+Alt+H 清场/恢复，共享中正在保护时无效、「未清场」时只能清场；游戏模式下注销）。
2. **钩子线程（detector）**：`SetWinEventHook(OUTOFCONTEXT | SKIPOWNPROCESS)`。识别共享开始/结束；保护中新出现的窗口在回调里直接 `SW_HIDE`（快路径）。
3. **core 线程**：唯一能改运行状态的地方。状态机、批量隐藏/恢复、写恢复日志。
4. **音频线程（muter）**：COM MTA，静音/恢复，清场前暂停正在播放的音视频、恢复时让它们继续播放；注册新会话通知，聊天软件新开的音频会话当场静音，保护期间另每 0.5 秒补扫兜底。

另有一个意图线程只装 `WH_MOUSE_LL`，记录最近一次点任务栏/托盘的时刻，识别双击中键，和钩子线程分开，避免钩子线程卡在跨进程 `ShowWindow` 时拖慢全系统鼠标。还有一个托盘扫描线程（第 6 阶段）只找名单程序的托盘图标、把结果发给 core，不改任何东西；藏和放回由 core 做。另有一个看门狗进程（v0.1.1，watchdog.rs，同一个 exe 加 --watchdog）：主进程崩溃或卡住时按恢复日志恢复，并提供应急热键 Ctrl+Alt+Shift+H，和主进程只通过心跳共享内存（win/heartbeat.rs）和专用窗口消息联系。还有一个横幅来源线程（v1.1，guard/toast_check.rs）：「只藏勾选的程序」时 core 把快路径藏掉的系统通知横幅交给它，它用 UI Automation 读来源程序名，不是勾选的就带放行标记（Shared）放回；跨进程读要几十毫秒，不能放在钩子回调和 core 里。

硬规则：

- **快路径不写盘、不打日志、不做重活**。钩子回调里只读原子量和本线程缓存，隐藏后把结果发给 core，由 core 写日志和恢复日志。
- **先写恢复日志，再动手**。core 和音频线程在隐藏窗口、静音之前追加一条记录；快路径隐藏的窗口由 core 收到消息后立即补记。
- **结束保护时先关快路径（`guard_active = false`），再恢复窗口**，否则刚恢复的窗口会被快路径再藏回去。
- 回调可能重入（跨进程 `ShowWindow` 是同步的），沿用 PENDING 队列模式，不要在回调里持有 `RefCell` 借用时调用会重入的 API。
- 永远不静音会议软件（`rules.neverMute` 和 `meetingApps` 里的进程）。
- 清场、恢复和共享期间本工具不得主动出现任何可见提示（静默原则，见系统设计「界面层」）；自己的每个窗口创建后立刻 SetWindowDisplayAffinity(WDA_EXCLUDEFROMCAPTURE)。

## 构建和验证

```powershell
cargo build                   # 调试版
cargo build --release         # 发布版（lto + strip，panic=unwind）
cargo test                    # 状态机、规则、恢复日志的单元测试
cargo clippy --all-targets
cargo fmt

.\target\release\pingfeng.exe             # 运行，控制台看日志
.\target\release\pingfeng.exe --recover   # 只按恢复日志恢复一次然后退出
.\target\release\pingfeng.exe --quit      # 让正在运行的屏风恢复全部后退出（安装包用）
.\target\release\pingfeng.exe --diag      # 生成排查包 %LOCALAPPDATA%\Pingfeng\diag-时间.txt
cargo run --release --example bench       # 性能基准（每次发布前跑，结果记进发布说明）
.\scripts\package.ps1                     # 打安装包和便携版 zip，放在 target\dist\（要 NSIS 3）
```

- 只用 MSVC 工具链（`x86_64-pc-windows-msvc`）。manifest 靠 MSVC 链接器嵌入。
- 运行时文件：`%LOCALAPPDATA%\Pingfeng\`（`logs\`、`recovery.journal`、归档的 `recovery.*.done`（留最近 5 份）、可选 `rules.json`）。
- 日志级别：环境变量 `PINGFENG_LOG`，例如 `PINGFENG_LOG=debug`。
- 平台相关代码都在 `#[cfg(windows)]` 后面；`core/machine.rs`、`store/` 是纯逻辑，在任何平台都能 `cargo test`。

## 编码约定

- 注释、日志、用户可见文案用中文；标识符用英文。
- 加依赖用 `cargo add`，不要手改版本号。新依赖先想清楚体积和是否必须。
- `unsafe` 只包住 Win32 调用本身，块要小；每个 `unsafe fn` 写清楚前提。
- 错误：模块内部用 `thiserror` 定义，应用层用 `anyhow`。钩子回调和线程边界不能 panic 外溢（`catch_unwind` 或直接吞掉错误）。
- 窗口类名、进程名只放在 `rules/default.json`，不要硬编码在逻辑里；类名匹配用前缀/后缀，不写死版本号（微信的 `Qt51514...` 会随 Qt 版本变）。
- 提交前跑 `cargo fmt`、`cargo clippy`、`cargo test`。

## 持续集成

.github/workflows/ci.yml：推送到 master 和 PR 时跑 fmt、clippy（警告算错）、测试；release.yml：推 v* 标签时打包并传到 Release。本地提交前照样自己跑一遍。

## Git

- 单人开发，直接在 `master` 上提交。
- 提交信息用中文，一句话说清改了什么；**不要**加任何 AI 署名或 Co-Authored-By 行。
- 不提交 `target/`、日志、恢复日志、本地规则覆盖文件。
