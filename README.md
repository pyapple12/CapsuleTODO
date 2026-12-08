# 🧊 CapsuleTODO

**简体中文** | [English](#english)

[![CI](https://github.com/pyapple12/CapsuleTODO/actions/workflows/ci.yml/badge.svg)](../../actions/workflows/ci.yml)
[![Version](https://img.shields.io/badge/Version-0.2.7-blue.svg)](../../releases)
[![Platform](https://img.shields.io/badge/Platform-Windows_10%2F11-0078D6.svg)](#-下载)
[![Rust](https://img.shields.io/badge/Rust-1.99-orange.svg)](https://www.rust-lang.org)
[![Vue](https://img.shields.io/badge/Vue-3-42b883.svg)](https://vuejs.org)
[![License](https://img.shields.io/badge/License-MIT-green.svg)](LICENSE)
[![Stars](https://img.shields.io/github/stars/pyapple12/CapsuleTODO?label=Stars)](../../stargazers)
[![Downloads](https://img.shields.io/github/downloads/pyapple12/CapsuleTODO/total?label=Downloads)](../../releases)

<p align="center">
  <img src="images/Github-Preview-Image.jpg" alt="CapsuleTODO —— 玻璃质感的桌面 Todo 看板（清单 / 气泡 / 白板 三屏预览）" />
</p>

---

## 中文版

一款玻璃质感的桌面 Todo 看板——常驻桌面一隅，随手记、随手勾。常态纯透明；打开详情板/浮板且窗口聚焦时才挂真实的 Windows 亚克力，收板或失焦立即回归透明；全应用固定暗色玻璃外观。再配上一枚全局热键，把任何软件里闪过的念头随手收进气泡。

### ✨ 功能亮点

- 🪟 **会呼吸的玻璃** —— 按需 DWM 亚克力（板开且聚焦时出现，收板/失焦即透明），固定暗色玻璃外观
- ⏳ **浮板失焦自动收起** —— 设置 / 归档 / 详情 / 气泡全文打开时，窗口失焦满 15 秒自动收起；重新聚焦或手动收板即取消
- 🌐 **中英双语** —— 设置板可切换 System / 中文 / EN；主窗与托盘提示即时切换，英文启动首帧不闪中文
- ⚡ **顺手捕获** —— 任意软件中按全局热键（默认 `Ctrl+Alt+C`），选中文字或图片直接捕获（自动复制），内容落为气泡并自动去重
- 🖼️ **图片气泡** —— 截图 / 图片文件也能收进气泡；单击看大图、双击用系统程序开原图，复制回保真
- 📝 **待办清单** —— 单击勾选入档、双击行内改名、拖拽排序、详情板写图文笔记（一段一块、Ctrl+V 直接贴图、图块可拖拽、Ctrl+Enter 保存并关板；有笔记的行左上角红点提示）
- 📏 **笔记边界** —— 单条详情笔记不超过约 10,000 字符、100 块；超出属非正常使用，不保证保存；粘贴内容超过上限时会静默失败（Ctrl+V 无反应，原文保持不变）
- 💬 **气泡便签** —— 图文混排捕获、只读详情可跨块框选复制、双击整条复制回、拖拽排序、满额提醒（默认 5 条可调）
- 🧽 **白板** —— 支持图文混排的随写随存草稿板
- 📌 **托盘常驻** —— 悬停托盘图标实时预览待办；双击标题缩回托盘；托盘菜单可开关置顶 / 贴边吸附
- 🎒 **绿色便携** —— 单文件 exe，数据全部落在同级 `configs\` 与 `data\`（图片存 `data\images\`）

### 📥 下载

从 [Releases](../../releases) 下载 `CapsuleTODO_v0.2.7_win_x64.zip`，解压到任意目录，双击 `capsule-todo.exe` 即用——无需安装、不写注册表，首次运行自动在 exe 同级创建 `configs\` 与 `data\`。备份/迁移 = 拷走这两个文件夹。

> 💡 Windows 10/11（64 位）。玻璃磨砂依赖系统合成器，部分 Win10 旧版本观感略有差异；macOS/Linux 适配在 Windows 版成熟后推进。

### 🧱 技术栈

| 层      | 选型                                | 说明                                        |
| ------- | ----------------------------------- | ------------------------------------------- |
| 📦 壳   | Tauri 2（Rust + 系统 WebView）      | 包体小（~15 MB），系统能力原生接入          |
| 🦀 核心 | 纯 Rust——状态机 / SQLite / 业务规则 | 全部业务逻辑在 Rust 侧，`cargo test` 直测   |
| 🖼️ 前端 | Vue 3 + TypeScript + Vite           | 只做展示，零业务逻辑                        |
| 🗄️ 存储 | SQLite（rusqlite）                  | 零配置本地库                                |
| 🪟 玻璃 | DWM SYSTEMBACKDROP 按需挂摘         | 板开且聚焦时系统级真亚克力，无组合引擎 hack |

### 🛠️ 开发

```bash
npm install         # 首次
npm test            # 前端 vitest（组件 / 交互）
cargo test          # Rust 核心全量测试（不依赖 UI）
npm run tauri:dev   # 开发运行（自动 build:diag + dev-diag；改前端后重启该命令即可）
npm run build       # 前端构建（含 vue-tsc 类型检查）
```

> 🔧 需要 Rust 工具链与 Node.js 26+；dev 模式运行时数据落项目根 `configs/` 与 `data/`。

### 🏗️ 架构一句话

待办状态机、持久化、校验、托盘状态机、热键运行时——全部业务逻辑为纯 Rust 并有测试覆盖；Vue 层只做渲染与命令转发。

### 📁 项目结构

```
CapsuleTODO/
├── core/                      # 🦀 Tauri 2 后端（版本单一来源：Cargo.toml）
│   ├── src/
│   │   ├── lib.rs             # 应用装配：单实例 / 窗口 / 托盘 / 热键 / 吸附 / 诊断 / 命令注册
│   │   ├── main.rs            # 薄入口（release 免黑控制台窗）
│   │   ├── todo.rs            # 待办纯逻辑（DTO + 文本 / 笔记块校验 + 龄期）
│   │   ├── bubble.rs          # 气泡纯逻辑（DTO + 捕获校验 + 文本 / 图片类型）
│   │   ├── block.rs           # 块模型纯逻辑（owner / kind / 块集不变量校验）
│   │   ├── storage.rs         # SQLite 仓储（todos / bubbles 壳 / blocks 三表；
│   │   │                      #   块软删除 / 图片落盘命名 / 引用计数 / 孤儿清扫 / 远端占位）
│   │   ├── html_paste.rs      # 剪贴板 HTML 解析（段落 / 图片 / 脚本样式剥离）
│   │   ├── image_fetch.rs     # 远端图下载（限长 / 超时 / 总预算 / 并发）
│   │   ├── util.rs            # 通用小工具（本地时间戳 / 日期换算 / 系统默认程序打开文件）
│   │   ├── diag.rs            # 诊断日志（log / warn / console 三出口，落 data/todo.log）
│   │   ├── dev_diag.rs        # dev-only 诊断插件（仅 dev-diag + debug 构建，release 不编译）
│   │   ├── test_support.rs    # 测试辅助（临时图片目录 RAII，仅 cfg(test)）
│   │   ├── settings.rs        # 设置持久化（位置 / 上限 / 热键 / 置顶 / 吸附 / 语言）
│   │   ├── locale.rs          # 界面语言解析（中英两值 + 系统语言探测 + 守候判据）
│   │   ├── paths.rs           # 运行时数据双落址（configs/ + data/ + data/images/ + 日志）
│   │   ├── capture.rs         # 圈选捕获（剪贴板等待状态机 + 合成复制 + 终端守卫）
│   │   ├── clipboard_image.rs # 剪贴板图片读写（编解码 + 文件引用 + 预览生成）
│   │   ├── hotkey.rs          # 全局热键（组合解析 + 注册线程）
│   │   ├── tray.rs            # 托盘（预览显隐状态机 + 自绘菜单 + 偏好切换）
│   │   ├── fullscreen.rs      # 全屏让位（前台窗口轮询）
│   │   ├── snap.rs            # 贴边吸附纯函数（按显示器工作区）
│   │   ├── glass_backdrop.rs  # 玻璃背板（按需 DWM SYSTEMBACKDROP：板开+聚焦挂 / 收板+失焦摘）
│   │   ├── window_icon.rs     # 窗口图标整定（按系统尺寸从 RT_GROUP_ICON 取帧）
│   │   ├── single_instance.rs # 单实例闸门（命名 mutex + 唤前事件）
│   │   └── commands/          # Tauri 命令层（todo / blocks / bubble / settings /
│   │                          #   tray_preview / tray_menu / window；核心脱离 Tauri 直测）
│   ├── capabilities/          # ACL 权限白名单（拖动等前端能力）
│   ├── build.rs               # Tauri 构建脚本（dev-diag 内联 ACL）
│   ├── icons/                 # 应用图标（五个 PNG + icon.ico + 设计源 + 生成脚本）
│   ├── tests/                 # 集成测试（真实文件库探针 / 排序迁移 / 图标配置断言）
│   ├── tauri.conf.json        # CSP / 打包配置（主窗改由 lib.rs 创建并注入首帧语言）
│   └── tauri.dev.conf.json    # dev-only 配置（诊断 capability）
├── ui/                        # 🖼️ Vue 3 前端（只做展示，零业务逻辑）
│   ├── src/i18n.ts            # 中英字典与语言入口（t / applyLocale / 注入首帧）
│   ├── src/components/        # 三页签 + 详情板 + 共用块编辑器 / 气泡只读视图 + 设置板等组件
│   ├── src/composables/       # 组合式逻辑（玻璃滑杆 / 整板阅读 / 罩死 / 拖拽 / 选区 …）
│   ├── src/styles/            # 样式层（玻璃卡 / 清单 / 气泡 / 详情 / 归档 …）
│   ├── src/dev/               # 冒烟基座 / mock / diagnostics（dev-diag 专用）
│   ├── tests/                 # vitest 组件与交互用例（jsdom）
│   └── types.ts               # IPC DTO 类型镜像（与 Rust serde 同源）
├── design/                    # 🎨 HTML/CSS/JS 设计原型（三页签全交互，观感事实参照）
├── images/                    # 🖼️ README 预览图与截图资源
├── release/                   # 📦 随包 README + 发版输入（notes/ 标题与正文）
├── configs/                   # ⚙️ 运行时设置 config.json（gitignore，运行时自建）
├── data/                      # 🗄️ 运行时数据 todo.db + images/ + todo.log（gitignore，运行时自建）
├── AGENTS.md                  # 📐 工程规范与协作纪律
├── CapsuleTODO_plan.md        # 🗺️ 总体规划与分期
├── z.plan.md                  # 📋 专题方案与全量审计归档
├── x.progress.md              # ✅ 任务清单与进度
├── y.problems.md              # 🐞 问题与远期改进备忘录
├── w.study.md                 # 🔬 项目分析报告（历史存档）
├── future-plan-001.md         # 🗓️ 图片气泡 / 详情 / 文件架讨论稿（已归档部分见内）
├── future-plan-002.md         # 🗓️ GitHub Pages / Wiki 方案记录
├── vitest.config.ts           # 前端测试配置
├── .gitattributes             # 换行统一（文本 LF / 二进制原样）
└── .agents/skills/            # 🤖 项目自建审计 skill
```

### 🗺️ 路线图

- ✅ 一期 —— 玻璃待办板（勾选入档 / 图文详情 / 拖拽排序）
- ✅ 二期 —— 剪贴板气泡 + 全局热键 + 白板（含图片气泡、气泡 / 白板图文块）
- ✅ 多语言化 —— 中英双语 + 语言设置（V0.2.6 已完成）
- ✅ 固定暗色外观 + 浮板失焦自动收（V0.2.7 已完成）
- ⏳ macOS / Linux 适配（暂缓）
- 🔭 三期 —— AI 辅助规范待办（暂缓，仅记录）

### 📄 许可

以 [MIT License](LICENSE) 开源。

### 🧬 系列

同作者当前三个桌面项目（点击项目名进入仓库，点击「最新发布」下载绿色包）：

| 项目            | 定位     | 仓库                                                                | 发布                                                                  |
| --------------- | -------- | ------------------------------------------------------------------- | --------------------------------------------------------------------- |
| CapsulePulse    | 记录时间 | [pyapple12/CapsulePulse](https://github.com/pyapple12/CapsulePulse) | [最新发布](https://github.com/pyapple12/CapsulePulse/releases/latest) |
| **CapsuleTODO** | 桌面清单 | [pyapple12/CapsuleTODO](https://github.com/pyapple12/CapsuleTODO)   | [最新发布](https://github.com/pyapple12/CapsuleTODO/releases/latest)  |
| AccelWorld      | 天穹时钟 | [pyapple12/AccelWorld](https://github.com/pyapple12/AccelWorld)     | [最新发布](https://github.com/pyapple12/AccelWorld/releases/latest)   |

---

<a id="english"></a>

## English

A glassmorphic desktop TODO board that lives in the corner of your screen — normally fully transparent; real Windows Acrylic appears only while a detail/floating board is open and focused, and is removed as soon as the board closes or focus leaves. It uses a fixed dark glass look. Plus a global hotkey to sweep fleeting thoughts from any app into bubbles.

### ✨ Highlights

- 🪟 **Glass that breathes** — on-demand DWM Acrylic (only while a board is open and focused; transparent when closed or unfocused) with a fixed dark glass look
- ⏳ **Focus-loss auto-close** — when Settings / Archive / Detail / bubble full-text is open and the window stays unfocused for 15 seconds, all boards close; refocusing or closing manually cancels the timer
- 🌐 **Chinese + English** — switch System / 中文 / EN in Settings; the board and tray tips update instantly, and the English first frame never flashes Chinese
- ⚡ **Frictionless capture** — press the global hotkey (default `Ctrl+Alt+C`) anywhere, even with text selected (auto-copy & capture); snippets land as bubbles, deduplicated automatically
- 🖼️ **Image bubbles** — screenshots and image files land as bubbles too; click to view large, double-click to open the original, copy back faithfully
- 📝 **Todo board** — one-click archive, inline rename (double-click), drag to reorder, rich text & image notes in the detail panel (one block per paragraph, Ctrl+V to paste images, drag image blocks, Ctrl+Enter to save and close; rows with a note show a red dot)
- 📏 **Note limits** — keep a note under about 10,000 characters and 100 blocks; exceeding this is outside normal use and is not guaranteed to save; a paste that would exceed the limit fails silently (Ctrl+V does nothing and the original content is kept)
- 💬 **Bubble tray** — rich text + image capture, read-only detail with cross-block selection and copy, double-click to copy the whole bubble, drag to reorder, configurable capacity reminder (default 5)
- 🧽 **Whiteboard** — a scratch pad with mixed text and images that saves itself
- 📌 **Tray-native** — hover the tray icon for a live todo preview; double-click the title to tuck the board back into the tray; top-most and edge-snap are toggled from the tray menu
- 🎒 **Portable** — a single exe; all data stays in `configs/` + `data/` beside it (images under `data/images/`)

### 📥 Download

Grab `CapsuleTODO_v0.2.7_win_x64.zip` from [Releases](../../releases), unzip anywhere, and run `capsule-todo.exe`. No installer, no registry writes — first launch creates `configs\` and `data\` next to the exe. To back up or migrate, just copy those two folders.

> 💡 Windows 10/11 x64. The acrylic effect depends on the OS compositor; older Win10 builds may look slightly different. macOS/Linux support is planned after the Windows release matures.

### 🧱 Built With

| Layer      | Choice                                             | Why                                                                            |
| ---------- | -------------------------------------------------- | ------------------------------------------------------------------------------ |
| 📦 Shell   | Tauri 2 (Rust + system WebView)                    | tiny footprint (~15 MB), native capabilities                                   |
| 🦀 Core    | Pure Rust — state machines, SQLite, business rules | all logic lives in Rust, directly unit-tested (`cargo test`)                   |
| 🖼️ UI      | Vue 3 + TypeScript + Vite                          | presentation only, zero business logic                                         |
| 🗄️ Storage | SQLite via rusqlite                                | zero-config local database                                                     |
| 🪟 Glass   | DWM `SYSTEMBACKDROP` on demand                     | real OS Acrylic while a board is open and focused; no composition-engine hacks |

### 🛠️ Develop

```bash
npm install         # once
npm test            # frontend vitest (components / interactions)
cargo test          # Rust core: full test suite, no UI required
npm run tauri:dev   # dev run (auto build:diag + dev-diag — restart this after UI edits)
npm run build       # frontend build incl. vue-tsc type check
```

> 🔧 Requires the Rust toolchain and Node.js 26+. Runtime data lands in `configs/` + `data/` at the project root in dev mode.

### 🏗️ Architecture in One Line

All business logic — todo state machine, persistence, validation, tray state machines, hotkey runtime — is pure Rust and covered by `cargo test`; the Vue layer only renders and forwards commands.

### 📁 Project Structure

```
CapsuleTODO/
├── core/                      # 🦀 Tauri 2 backend (version source of truth: Cargo.toml)
│   ├── src/
│   │   ├── lib.rs             # app wiring: single instance / window / tray / hotkey / snap / diag / commands
│   │   ├── main.rs            # thin entry point (no console window in release)
│   │   ├── todo.rs            # todo pure logic (DTO + text/note-block validation + age levels)
│   │   ├── bubble.rs          # bubble pure logic (DTO + capture validation + text/image kind)
│   │   ├── block.rs           # block model pure logic (owner / kind / block-set invariants)
│   │   ├── storage.rs         # SQLite repository (todos / bubbles shell / blocks;
│   │   │                      #   block soft-delete / image files / ref-count / orphan sweep / remote placeholders)
│   │   ├── html_paste.rs      # clipboard HTML parser (paragraphs / images / script-style stripping)
│   │   ├── image_fetch.rs     # remote image download (size / timeout / total budget / concurrency)
│   │   ├── util.rs            # shared helpers (local timestamps / date math / open file with the OS)
│   │   ├── diag.rs            # diagnostic log (log / warn / console, writes data/todo.log)
│   │   ├── dev_diag.rs        # dev-only diagnostics plugin (dev-diag + debug builds only)
│   │   ├── test_support.rs    # test helpers (temp image dir RAII, cfg(test) only)
│   │   ├── settings.rs        # settings persistence (position / limit / hotkey / on-top / snap)
│   │   ├── paths.rs           # runtime dual-location paths (configs/ + data/ + data/images/ + log)
│   │   ├── capture.rs         # selection capture (clipboard-wait state machine + synthetic copy + console guard)
│   │   ├── clipboard_image.rs # clipboard image I/O (codecs + file refs + preview generation)
│   │   ├── hotkey.rs          # global hotkey (combo parsing + registration thread)
│   │   ├── tray.rs            # tray (preview visibility state machine + custom menu + pref toggles)
│   │   ├── fullscreen.rs      # fullscreen yield (foreground-window polling)
│   │   ├── snap.rs            # edge-snap pure functions (monitor work area)
│   │   ├── glass_backdrop.rs  # glass backdrop (on-demand DWM SYSTEMBACKDROP: attach when board open + focused, detach on close/blur)
│   │   ├── window_icon.rs     # window icon tuning (system-size frames from RT_GROUP_ICON)
│   │   ├── single_instance.rs # single-instance gate (named mutex + activation event)
│   │   └── commands/          # Tauri command layer (todo / blocks / bubble / settings /
│   │                          #   tray_preview / tray_menu / window; cores testable without Tauri)
│   ├── capabilities/          # ACL allowlist (drag & other frontend capabilities)
│   ├── build.rs               # Tauri build script (dev-diag inline ACL)
│   ├── icons/                 # app icons (release set + design source + generator script)
│   ├── tests/                 # integration tests (real-file DB probe / sort migration / icon config)
│   ├── tauri.conf.json        # window / CSP / bundle config
│   └── tauri.dev.conf.json    # dev-only config (diagnostic capability)
├── ui/                        # 🖼️ Vue 3 frontend (presentation only, zero business logic)
│   ├── src/components/        # three tabs + detail / shared block editor / read-only bubble view + settings overlays
│   ├── src/composables/       # composables (glass slider / board read / mask-dead / drag / selection …)
│   ├── src/styles/            # style layer (glass card / list / bubbles / detail / archive …)
│   ├── src/dev/               # smoke-test harness & mocks (dev-diag only)
│   ├── tests/                 # vitest component & interaction specs (jsdom)
│   └── types.ts               # IPC DTO type mirror (same source as Rust serde)
├── design/                    # 🎨 HTML/CSS/JS design prototype (fully interactive, visual reference)
├── images/                    # 🖼️ README preview & screenshots
├── release/                   # 📦 portable-package README + release notes (title & body under notes/)
├── configs/                   # ⚙️ runtime settings config.json (gitignored, auto-created)
├── data/                      # 🗄️ runtime data todo.db + images/ + todo.log (gitignored, auto-created)
├── AGENTS.md                  # 📐 engineering conventions & collaboration discipline (Chinese)
├── CapsuleTODO_plan.md        # 🗺️ product plan & phases (Chinese)
├── z.plan.md                  # 📋 specs & full audit archive
├── x.progress.md              # ✅ task list & progress
├── y.problems.md              # 🐞 issues & future improvements memo
├── w.study.md                 # 🔬 project analysis report (historical archive)
├── future-plan-001.md         # 🗓️ image bubbles / detail / file shelf notes (partly archived)
├── future-plan-002.md         # 🗓️ GitHub Pages / Wiki proposal
├── vitest.config.ts           # frontend test config
├── .gitattributes             # line-ending policy (text LF / binaries as-is)
└── .agents/skills/            # 🤖 project-built audit skills
```

### 🗺️ Roadmap

- ✅ Phase 1 — glass todo board (check, archive, rich-text detail, drag reorder)
- ✅ Phase 2 — clipboard bubbles + global hotkey + whiteboard (incl. image bubbles, rich text + image blocks)
- ✅ Internationalization — Chinese + English UI with a language setting (V0.2.6, completed)
- ✅ Fixed dark look + focus-loss auto-close (V0.2.7, completed)
- ⏳ macOS / Linux adaptors (deferred)
- 🔭 Phase 3 — AI-assisted todo structuring (deferred, recorded only)

### 📄 License

Released under the [MIT License](LICENSE).

### 🧬 Series

Three current desktop projects by the same author (the project name opens its repository; "Latest release" downloads the portable zip):

| Project         | What it is                 | Repository                                                          | Release                                                                     |
| --------------- | -------------------------- | ------------------------------------------------------------------- | --------------------------------------------------------------------------- |
| CapsulePulse    | Work-time tracker          | [pyapple12/CapsulePulse](https://github.com/pyapple12/CapsulePulse) | [Latest release](https://github.com/pyapple12/CapsulePulse/releases/latest) |
| **CapsuleTODO** | Desktop todo board         | [pyapple12/CapsuleTODO](https://github.com/pyapple12/CapsuleTODO)   | [Latest release](https://github.com/pyapple12/CapsuleTODO/releases/latest)  |
| AccelWorld      | Accel World-inspired clock | [pyapple12/AccelWorld](https://github.com/pyapple12/AccelWorld)     | [Latest release](https://github.com/pyapple12/AccelWorld/releases/latest)   |
