# CapsuleTODO — Agent Guide

玻璃质感的桌面 Todo 看板：固定在桌面、以玻璃为基底，只呈现 Todo 清单供用户勾选的极简互动小程序；二期临时剪贴板（玻璃板上以气泡提示 + 白板，满额提醒可调）已收口，三期 AI 规范 Todo 与临时内容暂缓、仅记录待细化。总体规划见 `CapsuleTODO_plan.md`。

## 技术栈

| 组件     | 选型                                                                                                                                                                                                                                                                                                                                                   |
| -------- | ------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------ |
| 框架     | Tauri 2（Rust 后端 + 系统 WebView）                                                                                                                                                                                                                                                                                                                    |
| 前端 UI  | Vue 3 + TypeScript + Vite（只做展示，业务零含量）                                                                                                                                                                                                                                                                                                      |
| 核心逻辑 | 纯 Rust（状态机/持久化/业务规则，cargo test 直测）                                                                                                                                                                                                                                                                                                     |
| 存储     | rusqlite（SQLite，`data/` 双落址沿系列基线，一期定案后回改）                                                                                                                                                                                                                                                                                           |
| 玻璃效果 | **按需毛玻璃**（PATCH002.60 口径改定，2026-10-19 用户定案）：恒纯 alpha 透明窗 + **板开 && 窗口聚焦时**挂 DWMWA_SYSTEMBACKDROP 亚克力（深色基调声明 + 激活边框隐藏），收板 / 失焦立即摘回纯透明；前端 30% 分态纱保留（失焦纱 30% / 聚焦 0%）；组合栈路线（XAML Islands / WinAppSDK）与 WebView2 同线程互斥已实证封禁；macOS vibrancy / Linux blur 延后 |
| 通知常驻 | 一期定案：无系统通知常驻（板子常驻桌面即所见）；系统通知随后续需求另议                                                                                                                                                                                                                                                                                 |
| 测试     | Rust 侧 `cargo test`（核心逻辑直测）；前端 vitest + @vue/test-utils（jsdom，`ui/tests/`，`npm test`；PATCH002.65）                                                                                                                                                                                                                                     |

## 启动命令

```bash
npm run tauri:dev      # 开发运行（build:diag + dev-diag feature；Tauri CLI 走 npm devDep；tauri 目录沿系列名 core/，CLI 按 tauri.conf.json 探测）
cargo test             # Rust 层全量测试（不依赖 UI）
npm test               # 前端 vitest（组件 / 交互用例，jsdom）
npm run dev            # 前端热更开发
npm run build          # 前端构建校验（含 vue-tsc；产物 dist/ 内嵌进 exe，改前端后先 build 再 cargo build）
```

依赖：Rust toolchain、Node.js（26+）、Tauri CLI；平台依赖——系统 WebView、玻璃效果（Linux 需 compositor，见计划书 §2.4）。

## 架构要点

- **业务逻辑全在 Rust 侧**（项目学习目标，也是架构基线，沿系列）：Todo 状态机、持久化、业务规则全部放 core/src，前端只做展示与命令转发——禁止把业务逻辑写进 Vue 组件
- **平台分支约定**（PL026 定案，2026-10-11）：**纯逻辑模块禁 import tauri**（`todo` / `bubble` / `block` / `locale` / `snap` / `storage` / `settings` / `paths` / **`diag`**（PATCH002.62）/ **`single_instance`**（PATCH002.64）/ **`util`**——保 `cargo test` 免窗口可测）；**FFI 能力模块**（`glass_backdrop` / `hotkey` / `capture` / `clipboard_image` / `fullscreen` / **`window_icon`**（PATCH002.59））**收 Tauri 窗口类型或定义非 Windows 空桩** → **调用点零 `#[cfg]`**（平台知识集中一处）。判据：「调用点零分支」⇔「模块收窗口类型」⇔「模块 import tauri」一体三面不可拆（因 `hwnd()` 平台限定）；本族取"平台集中 + 调用点零分支"一侧（macOS/Linux 适配在即）。`tray.rs` 属**真平台分叉**（非 Windows 无托盘），保留调用点 cfg；详见 `z.plan.md` 附录 PL026
- **玻璃效果**（**PATCH002.60 口径改定**，2026-10-19 用户定案）：**按需毛玻璃**——常态恒纯 alpha 透明（"清单与气泡在完全透明下观感无问题"），**板开 && 窗口聚焦时**挂 `DWMWA_SYSTEMBACKDROP_TYPE = DWMSBT_TRANSIENTWINDOW`（系统亚克力，实时模糊背后桌面），**收板 / 失焦立即摘回** `DWMSBT_NONE`（DWM 材质焦点绑定，不摘会退回不透明灰板）；触发由前端按 `boardOpen && (windowFocused || windowDragging)` 驱动（`commands/window.rs::set_board_backdrop`，开板延时 200ms / 收板延时 200ms / 失焦立即摘）；窗口一次性整定深色模式声明（背板基调对齐主题）+ 边框隐藏（`DWMWA_BORDER_COLOR = NONE`）；前端 30% 分态纱保留（聚焦纱退 0%，`window-focus` 事件驱动）；实现落 `core/src/glass_backdrop.rs`（DWM 属性级接入，不初始化组合引擎）。**组合栈路线实证封禁**：OS XAML Islands 与 WinAppSDK DesktopAcrylicController 的组合引擎初始化均与 WebView2 同线程互斥（渲染期 stowed exception 崩溃，先后顺序无关，二分实证元凶=组合引擎本体）——勿再尝试；AccentPolicy 老管道仍可用但明度锁死（观感劣于系统背板，已弃）。系统背板零参数（模糊强度/颜色不可调，模糊强度偏大属系统行为）。编译期 `#[cfg(target_os)]` 分支互不影响；macOS/Linux 适配延后至 Windows 版成熟后 [problems#1]
- **运行时数据**：沿系列双落址基线——config.json 落 `configs/`、数据库与图片/日志落 `data/`（dev=项目根、release=exe 同级）；备份 = 直接拷 `configs/` + `data/`（含 `data/images/` 图片文件夹）
- **界面语言（PL029）**：前端用户可见文案一律走 `ui/src/i18n.ts` 的 `t()`（字典 key 单一来源，组件禁止硬编码中文）；Rust 派生且上屏的文案（图片气泡预览占位）走 `core/src/locale.rs` 的 `Locale` 字典；日志 / 注释 / 诊断 / `CommandError` 文案不翻。`config.json` 的 `language` 非法值**严格报错**（不属钳制白名单）；主窗由 `core/src/lib.rs` 的 `WebviewWindowBuilder` 创建并在首帧注入 `window.__CT_LOCALE__`（配置单一来源 = `lib.rs`，`tauri.conf.json` 不再声明主窗）；系统语言守候 30s 只在 `system` 模式广播 `language-changed`
- **storage 文件 I/O 边界（FIX017.5 登记）**：生产图片写入先**锁外准备文件**（唯一夹 + 原图 + 原子预览），锁内只写 DB / 事务；释放删除因 check+delete 必须原子而保留锁内，但改为**一次批量引用查询 + 逐夹删除**，单批文件夹数有限、每夹一次 `remove_dir_all`，属已登记的性能边界
- **预览卡点击 = 勾选（已知设计，2026-10-20 用户同步）**：托盘悬浮预览卡里点任意一行 = **勾选清单该行**（条目进归档板 ✓），**不是**打开详情板 ✗；要开详情板走"**归档板 → 勾选退回清单 → 清单里打开**" ✓。**详情板开着时点预览行仍会归档** ✓（预览窗与浮板无互斥），因此**关板后该条不在清单里属预期** ✓ —— 不是丢数据、不是 bug，勿当缺陷修 ✗
- **块模型（PL027 → PL028）**：清单详情 / 气泡 / 白板共用 `blocks(owner_kind, owner_id, …)` 有序块序列（text / image）——一段一行一块、文本块禁换行、至少一个文本块、单条 ≤10,000 字符 / 100 块；图块按 owner 前缀 `note_` / `bubble_` / `board_` 落盘，按内容 hash 复用、引用归零删文件；远端图先落中性 `🖼 …` 占位 + `source_url`（PL029 起；旧库 `🖼 下载中…` 启动归一），后台任务按 block_id 原子升级；气泡捕获按块切分、详情只读（框选 / 复制同清单详情）；白板为可编辑块宿主；编辑有防抖保存 + 关板 / 切页 flush，`Ctrl+Enter`（详情）/ `Ctrl+S`（白板）

## 目录规划

（实态，随版本演进更新——目录树与代码失实即纠偏，FIX013.7 纪律）

```
core/             # Tauri 2 后端（框架文件须与 Cargo.toml 同住）
  Cargo.toml      # 版本单一来源（version 三段式 X.Y.Z；dev-diag feature）
  build.rs        # Tauri 构建脚本：release 默认 ACL；仅 dev-diag feature 生成内联插件权限
  tauri.conf.json # version 字段省略（回落 Cargo.toml）；base capabilities = default + main-drag
  tauri.dev.conf.json # dev-only 配置：启用 dev-diag:default capability
  capabilities/   # ACL 权限（core:default + 拖动白名单；dev-diag 仅内联在 dev 配置）
  icons/          # 应用图标（五个 PNG + icon.ico，共六文件 + source.png 设计源，FIX012.1 替换一期占位；mk-icons.ps1 生成脚本入库，PATCH002.59——含"目录首帧必须 ≥48"断言）
  tests/          # storage_probe.rs（rusqlite bundled 冒烟探针）+ sort_order_migration.rs（PL013 五列/排序迁移集成测试，真实文件库）+ icon_config.rs（bundle.icon / ICO 首帧断言）
  src/
    lib.rs        # 应用装配：桌面固定（置顶/全屏让位/位置记忆/单实例/贴边吸附）+ 设置加载（含越界钳制）+ 诊断初始化 + 命令注册
    main.rs       # 薄入口（调 capsule_todo::run()）
    todo.rs       # 业务纯逻辑：TodoItem DTO + 文本校验 + 龄期裁决（禁 import tauri）
    bubble.rs     # 业务纯逻辑：气泡 DTO/快照 + 捕获文本校验（满额显隐裁决在前端，FIX004.23）
    block.rs      # 业务纯逻辑：BlockOwner / BlockKind / 块集不变量校验（PL028）
    storage.rs    # SQLite Repository（todos / bubbles 壳 / blocks 三表，参数化 SQL；PL028 多态块 CRUD + 三域迁移 + 域内引用计数/孤儿清扫 + 远端占位原子锚点）
    paths.rs      # 运行时数据双落址解析（data/ + data/images/ 图片目录 + configs/ + data/todo.log 诊断日志路径（PATCH002.62），目录自建）
    settings.rs   # 运行时设置持久化（窗口位置 + 气泡提醒上限 max_bubbles + 气泡热键 + 置顶 always_on_top + 吸附 snap_to_edge + 主题三态 theme + 界面语言 language，JSON 原子写；上限/主题越界钳制、语言非法严格报错收敛此单点）
    locale.rs     # 界面语言解析（PL029：Locale 两值 + 系统语言探测 + resolve + should_emit；禁 import tauri）
    util.rs       # 通用小工具（PL027：本地时间戳 / 日期换算 / 系统默认程序打开文件——从域专属文件抽出，跨域共用；平台分叉收文件内、调用点零 cfg）
    diag.rs       # 诊断日志（PATCH002.62：log/warn_diag/console 三出口 + cfg(test) 不落盘——release GUI 子系统无控制台，失败日志落 data/todo.log）
    dev_diag.rs   # dev-only 诊断插件（FIX014.38：仅 dev-diag feature + debug 构建；release 不编译/不注册）
    test_support.rs # 测试辅助（FIX017.14：临时图片目录 RAII；仅 cfg(test) 挂载）
    window_icon.rs # 窗口图标整定（PATCH002.59：LoadImageW 按系统图标尺寸从 RT_GROUP_ICON 取帧 + ICON_BIG/ICON_SMALL 同设；非 Windows 空桩，调用点零 cfg）
    single_instance.rs # 单实例闸门（PATCH002.64：进程第一行判重——命名 mutex（默认安全描述符；跨会话靠 ACCESS_DENIED 判重并留痕）+ 唤前命名事件；零副作用退出第二实例；不 import tauri）
    fullscreen.rs # 全屏让位（逐边包含判定纯函数 + user32 轮询线程；置顶关闭时休眠；PL026：非 Windows 空桩，调用点零 cfg）
    glass_backdrop.rs # 玻璃背板（**PATCH002.60 口径改定：按需毛玻璃**（板开 && 聚焦挂摘，前端驱动）+ 深色声明/边框隐藏 + PATCH002.63 抽出 hide_active_border 供浮窗复用；PL026：收窗口 + 非 Windows 空桩，调用点零 cfg）
    hotkey.rs     # 全局气泡热键（PL015：组合键解析纯逻辑 TDD + RegisterHotKey 注册线程；PL026：非 Windows 空桩，调用点零 cfg）
    capture.rs    # 圈选捕获（PL016：剪贴板等待纯状态机 + 合成 Ctrl+C 两段式 + 前台终端守卫；PL024 双通道演进 wait_clipboard_capture）
    clipboard_image.rs # 剪贴板图片读写（PL024/PL025：DIB/PNG 编解码 + 格式嗅探 + CF_HDROP 读写 + 大图预览生成，Win32 FFI 薄壳，image crate）
    html_paste.rs # 剪贴板 HTML 纯逻辑解析（段落/图片；script/style/注释剥离、限长）
    image_fetch.rs # 远端图下载（单张/总字节/超时/并发预算；FIX014.21 只计成功字节）
    snap.rs       # 贴边吸附纯函数（PL017：四边 ±阈值过冲窗口判定，RectI32 入参 TDD；FIX020.2 按显示器工作区吸附）
    tray.rs       # 托盘（PL018-021：预览显隐四态状态机 + 单一守候线程 + 自绘菜单窗锚定/点外守候 + 菜单勾选落库）
    commands/     # Tauri 命令层（mod.rs 上下文与错误封装 / todo.rs / blocks.rs / bubble.rs / settings.rs / tray_preview.rs / tray_menu.rs / window.rs（PATCH002.60 板开合背板））
ui/               # Vue 前端（App.vue 三页签骨架 + src/i18n.ts 中英字典/语言入口 + src/components/ 十四组件（含 BlockEditor / BubbleBlockView）+ src/composables/ 组合式 + src/styles/ 样式层 + src/dev/ 冒烟基座与 diagnostics.ts + tests/（vitest 用例，PATCH002.65）；types.ts 镜像 IPC DTO；根 vitest.config.ts）
scripts/          # 开发工具脚本（tauri.mjs：统一 npm run tauri / tauri:dev 的 dev-diag 参数）
configs/          # 程序读的固定参数与用户参数（config.json 窗口位置，运行时写入，gitignore）
data/             # 运行时数据（todo.db + images/ 图片载荷 + todo.log 诊断日志，gitignore，运行时自建）
images/           # README 预览图与截图资源（Github-Preview-Image.jpg 等）
release/          # 随包 README 与发布输入（notes/ 标题与正文入库；exe / zip 二进制 gitignore）
.gitattributes    # 换行策略：文本统一 LF、二进制原样（V0.2.3.38；Windows CI 防 CRLF）
README.md 等文档  # 项目说明 / 计划书 / 方案与审计 / 任务清单 / 问题备忘录 / 研究存档 / 后续方案
.agents/skills/   # 项目自建 skill（audit-project / audit-report / progress-task）
.temp/            # 临时脚本与文件（gitignore）；探针、验证记录放这里
y.problems.md     # 问题与远期改进备忘录（只增不删、编号递增；任务清单以 [problems#N] 引用）
```

## 任务清单纪律（x.progress.md，系列 2026-09-10 定案）

- **条目做法必须写到文件/函数级**：`—— 做法` 部分要指明改哪个文件、哪个函数/模块、新增什么结构/命令/表、怎么改（细到可照做）；禁止一句话概括后只留验证方式（CapsulePulse PL005 初版条目因做法缩略被退回重写，此为系列先例）
- **验证方式必须可执行、可断言**：写明用例名/命令/live 步骤；TDD 任务先写红灯用例再实现
- **编号轨道三线**（2026-10-04 定案）：`PL{NNN}` 功能里程碑 / `FIX{N}` 审计修复（audit-report 生成）/ `PATCH{NNN}` 小修小改——用户日常提出的小功能与小调整（不源自审计、不走审计轮），编号自 PATCH001 递增；方案入 z.plan.md 附录 PATCH{NNN}、执行条目入 x.progress.md `### PATCH{NNN}` 组，做法/验证标准与 PL 同规
- **A/FIX 编号绑定**（2026-10-04 定案）：审计报告附录 `A{NNN}` 与其修复任务组 `FIX{NNN}` **恒同号**（A013↔FIX013）；取号 = 下一可用 FIX 号（max+1，A 侧不独立取号），轮次叙述（"第 N 轮"）与编号解耦——FIX 号被非审计批占用时审计顺延取号防撞号（首例：第 11 轮审计 = A013/FIX013，因 FIX011/FIX012 已被观察项清理批与打包发布批占用）
- **已完成组全量保留、只增不删**；两个区内部从上到下 = 从旧到新，新组追加在区末尾（详见 x.progress.md 头部规则）
- 立项方案（z.plan 附录）的实现措施与任务条目同标准：一律拆到文件/函数级

## 自动格式化与静态检查（硬性工作流，替代 LSP）

> ZCode 无自动 LSP / Formatter 挂载机制，本节即强制工作流：**改完必须跑，不通过不得宣称完成**；环境缺工具时先报告用户，不得静默跳过。

- **编辑任何 `.rs` 文件后**：依次运行 `cargo fmt`、`cargo clippy --all-targets -- -D warnings`、`cargo check`，三条全过才算完成
- **编辑前端文件（`.ts` `.tsx` `.vue` `.css`）后**：运行 `npx prettier --write <file>`；若改动含逻辑（非纯样式），还需 `npx vue-tsc --noEmit` 通过
- **编辑 `.md` 后**：运行 `npx prettier --write <file>`（本文件与计划书等均适用）
- **Rust 文档注释与签名变更后**：`cargo doc --no-deps` 确认无 broken intra-doc link（可与其他检查合并跑）
- **提交前全量门禁**：`cargo fmt --check` + `cargo clippy -D warnings`（默认与 `dev-diag`）+ `cargo test`（默认与 `dev-diag`）+ `cargo doc` + `npm test` + `npm run build` + `npm run build:diag` + prettier（PATCH002.65 起前端测试纳入门禁）

## 修改后查缺补漏（硬性工作流，A010 实证）

> 与上方门禁并列的强制复查动作：门禁兜编译与格式，本节兜**自查结构性盲区**。依据 = A007–A010 四轮审计连续抓出上轮修复未竟面（每轮三组）的实证——机械性遗漏（笔误/编译器可查/明显同构写点）自查可兜，以下四类是自查盲区，修改后必须主动执行对应动作；修复域内同构穷举（"还有哪些同款"）始终是第一动作，本节补的是穷举方向之外的面。

- **"校验 + 延迟执行"模式**（定时器回调/异步 then/事件回调/拍子/哨兵）：任何"先校验后动作"的修复，必须追问**"校验通过到实际执行之间，世界会变吗"**——条目可删、条目可切、状态可翻转；校验在入口 ≠ 行为时刻有效（判例：FIX009.4 堵全入口漏拍子到点复核；FIX008.7 同类先修却未类推）。
- **注释/文档类修复**：同表述**全仓 grep**（跨文件常多处同款）——只改条目框定处必留漏网（判例：FIX009.9 改两处，A010 抓出 tray.rs×2 + lib.rs×1 三处"唯一调用者"漏改）。
- **新增变体/结构/常量/字段**：回查项目**登记面先例**逐个补位——CommandError 新变体须补序列化契约测试断言（A004 Hotkey / A006 Window 先例）；新字段须核 settings 模块头、types.ts 镜像、mock 镜像；新容错降级须登记容错白名单（判例：FIX009.8 漏契约断言；settings 模块头停留 PL015）。
- **数据流上游修改**：改 emit 载荷/返回值/命令行为时，**追到全部下游消费端核完再收口**——跨组件回落、模板绑定、监听器都在列（判例：FIX009.4 未追 App.vue `?? item` 回落复活已删条目）。

> 边界认知（自查不可替代审计）：修复者复查可消除"改动域内"的遗漏，而独立时序推演、全库陌生化扫描、跨轮次惯例对照是审计轮的不可复制视角——宣称"按审计标准复查过"时不得说满，收敛判据以审计报告为准。

## 审计颗粒度（A019 定案，2026-10-25）

- **只把正常可达、可复现、影响正常数据/交互/门禁的问题列入 P0–P3**；极端操作组合、几乎不可达的时序窗口、用户刻意构造的输入，一律只记录为**参考级观察项**，不创建防御性修复。
- 判定必须写明实际触发路径与正常用户能否到达；无法在正常使用下复现的“理论缺口/需验证”最多参考级，不得升 P。
- 既有豁免（T14、P43、T33–T42 等）继续按定案执行；新审计不得用“防御性”“万一”或理论时序重新打开。
- P 级修复必须能对应正常使用场景、正常数据保真或确定性的 CI 门禁失败；否则降为观察项。

## 工程原则（设计哲学，所有项目通用）

> 设计哲学总纲（18 条 / 5 大类，与用户级 instructions.md 同源）；下文"代码规范"为项目细则，两者冲突时以本项目边界为准。

### 核心思想

- 以第一性原理思考问题：理解需求背后的真实目标，而非直接套用已有模式或技术方案。
- 优先解决本质问题，避免为假设中的未来需求提前设计复杂系统。
- 在保证长期可维护性的前提下，选择当前最简单、可靠、清晰的实现方案。

### 简洁与设计

- 遵循 KISS：优先选择简单直接的实现，避免不必要的复杂度。
- 遵循 DRY：避免重复逻辑，但不要为了消除少量重复而创建过度抽象。
- 遵循 SOLID 思想：职责清晰、降低模块耦合，提高可维护性和扩展能力。

### 架构

- 不长期保留废弃方案：优先删除过时代码，而不是增加兼容层、fallback 或临时迁移逻辑。
- 不进行未经验证的架构设计：避免提前引入抽象、配置和间接层。
- 从最小可工作的版本开始逐步演进，每次修改建立在已有可运行系统之上。
- 永远不要用未来可能需要的复杂性，牺牲当前产品的可用性。

### 代码质量

- 保持模块职责明确，避免一个模块承担过多职责。
- 优先使用成熟、稳定、维护良好的第三方库，而不是重复造轮子。
- 使用项目已有依赖解决问题之前，不要随意新增依赖。
- 在引入新方案前，先检查已有代码、依赖、文档和能力。
- 避免为了"看起来更优雅"而增加实际复杂度。

### 工程决策

- 优先选择长期可维护的方案，而不是只能临时运行的解决方案。
- 代码应该服务于业务目标，而不是为了展示技术复杂度。
- 如果简单方案已经满足需求，不要主动升级为复杂方案。

## 函数注释规则（Rust / TypeScript）

- **Rust**：每个函数定义上方紧跟 `///` 文档注释（中文），说明用途和核心逻辑（1-3 行）；公开 API 的参数、返回值、panic 条件用 `/// # 参数` / `/// # 返回` / `/// # Panics` 小节补充；**禁止无文档注释的 `pub` 函数**
- **Rust 模块**：每个 `.rs` 文件顶部用 `//!` 模块注释说明文件职责、设计理由（为什么这样做）、关联的配置或外部依赖
- **TypeScript / Vue**：导出函数与组合式函数用 `/** */` 中文注释说明用途和核心逻辑（1-3 行）；复杂内部函数同样注释
- **禁止以注释替代类型**：能用类型签名表达的约束（`Option` / `Result` / 联合类型）不写进注释
- 单行 `//` 注释用于解释"为什么"，不复述代码本身做什么

## 工具使用纪律（强制）

- **禁止使用 shell 读取文件（最高优先级）**：任何 shell 读取/搜索方式（`Get-Content`、`cat`、`type`、`Select-Object`、`Select-String`、`findstr`、`rg` 等）一律禁止；读取只用 `read`，搜索只用 `grep` / `glob`。违反即任务未完成，必须立即停止并改用专用工具。
- **读文件只用 `read`**：禁止用 shell 的 `Get-Content` / `cat` / `type` / `Select-Object` 读取文件内容。
- **搜内容只用 `grep` / `glob`**：禁止用 `Select-String` / `findstr` / `rg` 搜源码、配置、文档；二进制扫描（如 release exe 字符串检查）除外。
- **shell 边界**：shell 只用于构建、测试、git、进程管理、二进制扫描等必须走命令行的操作；不得为了“顺手”把文件读取或文本搜索塞进 shell。
- **禁止 `;` 串联无关命令**：一次 shell 调用只做一个目的；只有同一目的的必要步骤才允许串联。
- **遵守级别**：强制。违反视为任务未完成，先纠正再继续。

## 代码约定（Rust + Vue/TS）

- **注释语言**：所有注释与文档注释使用中文；注释符号：Rust 用 `//` `///` `//!`，TS/Vue 用 `//` `/** */`，禁止其他语言注释符号
- **命名风格**：Rust 由编译器强制——函数/变量 `snake_case`、类型 `CamelCase`、常量/静态 `UPPER_CASE`；TS/Vue 变量函数 `camelCase`、类型/组件 `PascalCase`、常量 `UPPER_CASE`
- **私有性**：Rust 模块内部使用收敛可见性（默认私有，跨模块用 `pub(crate)`，慎用 `pub`）；TS 模块内部用 `_` 前缀表示内部私用，外部模块不应直接调用
- **入口**：可执行 crate 有 `fn main()`；Tauri 命令参数与返回值走 serde 类型定义
- **类型**：Rust 强类型天然覆盖；TS 禁止 `any`，优先显式标注，接口用 `interface`/`type`，跨进程数据结构用 serde + TS 类型定义单一来源
- **数据结构**：配置聚合优先用 Rust struct + `serde::Deserialize`（对应设置持久化 / 通知参数 / 窗口配置），不做散装 HashMap 取值
- **use / import 顺序**：Rust——标准库 → 第三方 crate → 本地 crate/模块，组间空行（rustfmt 默认分组）；TS——外部包 → 内部模块，组间空行
- **字符串格式化**：Rust 优先 `format!("{var}")` 内联变量写法；TS 优先模板字符串，避免 `+` 拼接
- **集合构建**：Rust 优先 iterator 适配器链（`map`/`filter`/`collect`）而非手写 for 循环构建集合
- **布尔判断**：用 `if x` / `if !x`（TS 用 `if (x)` / `if (!x)`），而非与字面量显式比较
- **空值判断**：Rust 用 `Option::is_none()` / `is_some()` 及 `match`/`if let`；TS 用 `x == null` / `x != null` 同时覆盖 null 与 undefined，禁止与 `undefined` 单独比较
- **错误处理**：Rust 禁止在业务代码散落 `unwrap()`/`expect()`——核心逻辑用 `thiserror` 定义错误类型，应用顶层用 `anyhow`；错误必须向上传播或明确记录，禁止空 `catch`/`let _ =` 吞错；TS 避免 `catch {}`，至少记录日志
- **行长度**：每行尽量不超过 100 字符（rustfmt `max_width = 100` 默认值；超过时在运算符或逗号后换行）
- **格式化自动化**：空格、缩进、引号、尾逗号等排版细节**以 rustfmt 与 prettier 输出为准**，不手工对齐；普通字符串双引号（TS 由 prettier 配置保证）
- **路径处理**：Rust 强制使用 `std::path::Path` / `PathBuf`，禁止手拼字符串路径；运行时数据目录经配置解析，禁止硬编码机器路径；TS 使用 `path.join` / `URL`，禁止字符串拼接路径
- **临时文件**：所有临时生成的脚本/文件必须写入项目根目录下的 `.temp/` 文件夹（gitignore），禁止散落在源码目录
- **文件修改必须用 edit 工具**：修改既有文件（.rs/.ts/.vue/.md/.json/.toml）一律用 edit 的精确 oldString/newString 替换，禁止用 python -c 或 PowerShell 脚本做内容替换（易踩引号/缩进坑）；新建 .temp 探针脚本不受限
- **版本双轨**：机器版本只存 `core/Cargo.toml` 的 `version`（三段式 X.Y.Z，Cargo 强制 semver，本项目单 crate 非 workspace）；对外正式文本（commit 标题、README 徽章、发布说明）一律写四段式 `VX.Y.Z.R`——前三段与 Cargo.toml 一致，第四段 R 为修订号，只随提交历史记录、不入任何配置文件（递增规则见"Commit 提交规范"）；**README 徽章与下载链接的口径分工（FIX013.6 定案，2026-10-04）**：徽章 = 代码版本，随 Cargo.toml bump 即时推进（发布前短暂超前属正常态）；下载链接 = 实际发布产物，默认在 GitHub Release 发布后更新；发版提交中也可按用户要求提前改（发布完成前短暂 404，需在提交说明中注明）；release/README.md 版本脚注 = 发布产物组成部分，随打包时点更新（本次发布件为 V0.2.6）；`tauri.conf.json` 省略 version 字段（Tauri 回落读 Cargo.toml），`package.json` 的 version 为 npm 生态必填字段、不参与发布——豁免于单一来源，不派生不注入（对齐系列项目 FIX001.25 豁免先例）
- **Shell 命令**：执行命令前先检测当前 shell（`echo $SHELL` 或检查系统），本机 Windows 环境；避免使用 Linux-only 或 PowerShell-only 工具，优先跨 shell 兼容命令
- **PowerShell 中文编码**：bash 工具的 pwsh 会话带 `-NoProfile`，不加载 `$PROFILE`，输出中文前必须先设置编码：`[Console]::OutputEncoding = [System.Text.Encoding]::UTF8;`
- **Git 操作**：未经用户明确要求，不得擅自执行 `git add`、`git commit` 或任何其他 Git 写操作

## Commit 提交规范

- **标题行**：`<type>: V<版本>，<摘要>`——版本为四段式 `VX.Y.Z.R`（如 `V0.1.0.1`）：前三段与 `core/Cargo.toml` 的 `version` 一致，第四段 R 为修订号（不入配置文件，见下条）；摘要一句话概括核心
- **版本递增**：`feat`/`fix`/`refactor`/`perf` 提交前先 bump 第四段 R（R+1）；前三段在 `Cargo.toml` 中推进时 R 回到 1；`docs`/`test`/`style`/`chore` 不强制
- **type 全集**（conventional 风格）：`feat` 新功能 / `fix` 修复 / `refactor` 重构（行为不变）/ `perf` 性能 / `docs` 文档 / `test` 测试 / `style` 格式 / `build` 构建依赖 / `ci` CI / `chore` 杂项 / `revert` 回滚
- **正文**（默认必写，仅 docs/style 微调可省）：`- ` 列表逐条"具体做了什么"，每条一个功能块、一行自然中文、≤ 100 字符；体例＝`主题：内容（细节；细节）`，同主题多细节用 `；` 分隔。样例：`- 计时状态机：Idle/Running/Paused 三态 + start/pause/resume/total 四操作（暂停继承累计、时间源可注入）`
- **禁止项**：内部编号（PL001.1/FIX001.2 等任务编号）、验证/回归数字（如"全量回归 506 项通过"）、英文混排描述
- **记账项不进正文**：版本推进（`core/Cargo.toml`、README 徽章、下载链接）与文档同步 / 归档（发布章节、计划与审计附录、任务清单）不单独成条、不写进提交正文；正文只写功能与修复本身，版本号由标题承载
- **轮次禁令**：提交标题与正文严禁出现“第几轮”“本轮”“第 N 轮审计”等轮次描述；只写具体改动、范围与影响，不写轮次背景或过程叙事
- **提交范围**：一个版本的所有连带改动一次提交（源码 + 配置 + 文档同步）
- **GitHub 身份与远程**：远程 `git@takechance:pyapple12/CapsuleTODO.git`（SSH 别名 `takechance` = pyapple12 账号，密钥 id_b_takechance，经 socks5 127.0.0.1:10808）；仓库级身份 `git config user.name pyapple12` + `user.email takechance_bao@188.com`（覆盖全局 YiYi 身份，与系列同款做法）
- **流程**：每次提交前 AI 必须 `git status` + `git diff`（含 `--stat`）核对改动范围无误，再草拟完整 commit 内容（add 清单 + 标题 + 正文）交用户确认；用户审阅后自行执行 `git add`/`git commit`/`git push`（AI 不执行任何 git 写操作）

## 发布注意事项（Release 流程，2026-10-10 定案；2026-12-01 自动发版更新）

> 目标：绿色单 exe 发版一条龙。**默认走自动发版：推送 tag 后由 GitHub Actions 构建、压缩并创建 Release**；本机只负责代码、文档、commit 与 tag。`release/notes/` 下的标题与正文是发布输入，workflow 只消费，不生成文案。手工打包 / 上传仅作为 workflow 故障时的回退路径。

### 命名与口径

- **tag**：`v<X.Y.Z>`（三段式，如 `v0.2.6`）；annotated tag。
- **Release 标题**：读取 `release/notes/v<X.Y.Z>.title.txt`，单行 `CapsuleTODO V<X.Y.Z> —— <主功能摘要>`；不得写四段 R。
- **Release 正文**：读取 `release/notes/v<X.Y.Z>.md`；中英双语，先整段中文、再整段英文；**不得含 H1**，从 `## 🚀 更新内容` 开始，避免与 Release 页面标题重复。
- **资产名**：`CapsuleTODO_v<X.Y.Z>_win_x64.zip`；zip 内仅 `capsule-todo.exe` + `README.md`，根目录平铺，不带 `configs/`、`data/`。
- **Release 正文结构**：🚀 更新内容（✨ 新特性 / 🛠️ 优化 / 🐛 修复 / 📝 说明）+ 对应英文段；「修复」从 `git diff <上个tag>..HEAD` 全量提取，每条一句话；没有的小节直接删掉，不留空标题。
- **README 双口径**（沿版本双轨）：徽章 = 代码版本（随 `Cargo.toml` 即时推进）；下载链接 = 实际发布产物。默认严格双轨——Release 成功后再改链接；若提前改，必须在提交说明中注明预期短暂 404。
- **版本双轨**：`core/Cargo.toml` 只存三段 `0.2.6`；提交标题与对外文本用四段 `V0.2.6.1`（R=1）；tag 用三段 `v0.2.6`。

### Release 输入文件写法

每次发版新增两个入库文件：

- `release/notes/v<X.Y.Z>.title.txt`：单行标题，例如
  `CapsuleTODO V0.2.6 —— 中英双语与语言设置`
- `release/notes/v<X.Y.Z>.md`：Release 正文，中英双语，**不得含 H1**，中文段示例：

```markdown
## 🚀 更新内容

### ✨ 新特性

- ...

### 🛠️ 优化

- ...

### 🐛 修复

- ...

### 📝 说明

- Windows 10 / 11（64 位），绿色单文件 exe，无需安装、不写注册表；
- 升级保留原有 `configs\` 与 `data\` 数据；建议升级前先备份这两个文件夹。

---

## English

## 🚀 What's New

### ✨ New

- ...

### 🛠️ Improved

- ...

### 🐛 Fixed

- ...

### 📝 Notes

- Windows 10 / 11 x64; portable single exe, no installer and no registry writes;
- Existing `configs\` and `data\` data is preserved on upgrade; back them up first.
```

- 没有的小节直接删除；标题文件只允许一行，不得写 `#`。
- `release/README.md` 仍是随 zip 分发的使用说明：发版前更新版本脚注与中英更新日志，zip 只收这份 `README.md`，不收 `release/notes/`。

### 自动发版（主路径，tag 触发）

1. **改代码 + 测试**：功能 / 修复完成，相关测试通过。
2. **推进版本**：`core/Cargo.toml` 三段版本改为目标版本；`core/Cargo.lock` 随 cargo 自动更新。
3. **更新随包文档**：`release/README.md` 补版本脚注与中英更新日志；`README.md` 更新徽章，下载链接按上面的双轨口径处理。
4. **生成 Release 输入**（必须入库）：`release/notes/v<X.Y.Z>.title.txt` 与 `release/notes/v<X.Y.Z>.md`。
5. **全量门禁**：`cargo fmt --check` / clippy（默认与 dev-diag，`-D warnings`）/ `cargo test`（默认与 dev-diag）/ `cargo doc --no-deps` / `cargo check --release --locked` / `npm test` / `npm run build` / `npm run build:diag` / prettier / `git diff --check`。
6. **提交并推送**：源码 + Cargo 版本 + README + release/README + release/notes 一次提交；`git push origin main`。
7. **打 tag 并推送**：`git tag -a v<X.Y.Z> -m "CapsuleTODO V<X.Y.Z> —— <摘要>"` + `git push origin v<X.Y.Z>`；tag 必须指向含最终文档的提交。
8. **GitHub Actions 自动执行**（`.github/workflows/release.yml`）：
   - 触发：`push` tag `v*`；或 Actions → Release → Run workflow（输入已存在的 tag）；
   - 运行于 `windows-latest`，使用内置 `GITHUB_TOKEN`（`permissions: contents: write`），不需要个人 PAT；
   - 校验 tag 与 `core/Cargo.toml` 版本一致、title / notes 文件存在且标题单行；
   - `npm ci` → `npm run tauri build -- --no-bundle`；
   - 校验 exe 文件版本；
   - 复制 exe 到 `release/`，打包 `CapsuleTODO_v<X.Y.Z>_win_x64.zip`，生成 SHA256；
   - 用 title 文件作标题、notes 文件作正文，创建 Release 并上传 zip + SHA256。
9. **发布后核对**：Release 标题 / 正文 / 资产名 / 下载链接无 404；若 README 下载链接采用严格双轨，补一条 docs 提交更新链接；关闭相关 Issue。

### 手工回退（仅 workflow 故障时）

1. 按自动流程完成版本、文档、notes、门禁、commit。
2. 打 tag 并推送。
3. 本机停止运行实例后构建：`npm run tauri build -- --no-bundle`。
4. `core/target/release/capsule-todo.exe` → `release/capsule-todo.exe`。
5. 用 `release/capsule-todo.exe` + `release/README.md` 打 `CapsuleTODO_v<X.Y.Z>_win_x64.zip`。
6. 用 `release/notes/v<X.Y.Z>.title.txt` 作标题、`.md` 作正文，手动创建 GitHub Release 并上传 zip。
7. 发布后核对并记录 workflow 故障原因；修好后恢复自动路径。

### 注意点（坑）

- **`.temp/` 是 gitignore 的**：Release 文案必须放 `release/notes/` 并提交；`.temp` 只能放草稿，CI 看不到。
- **Release 正文不得再写 H1**：GitHub 已用 Release 标题作页面一级标题；正文从 `##` 开始，否则出现两个标题。
- **tag 必须指向含最终文档的提交**：先提交 docs / notes 再打 tag；workflow 会校验 tag 与 Cargo 版本一致。
- **`--no-bundle` 必加**：默认会跑 Windows 安装器打包（NSIS/MSI），绿色单 exe 分发不需要。
- **`release/*.exe`、`release/*.zip` 已 gitignore**：二进制不入库，只有 `release/README.md` 与 `release/notes/*` 入库。
- **本地手动发布用 `GH_TOKEN`**：本机 `gh` 默认账号只读；需要手动创建 Release 时使用 pyapple12 的 Token，且不得写入仓库或 workflow。CI 使用内置 `GITHUB_TOKEN`。
- **Release 已存在会失败**：同版本重复触发不会覆盖；改版本或先处理旧 Release。
- **draft 选项**：如需发布前人工复核，在 workflow 的 `gh release create` 加 `--draft`；默认直接公开。
- **构建前停运行实例**：本地回退构建时 exe 被占用会导致覆盖失败（os error 5）。
- **图标**（PATCH002.59）：`core/icons/` 需五个 PNG + `icon.ico`（共六文件：`32x32.png` / `64x64.png` / `128x128.png` / `128x128@2x.png` / `icon.ico` / `icon.png`）并与 `tauri.conf.json` 的 `bundle.icon` 同步；`icon.ico` 目录首帧必须是"大帧"（≥48，现为 64），否则任务栏 / Alt+Tab 发糊；生成 / 改图标走 `core/icons/mk-icons.ps1`，其第 4 步直读目录首帧断言；该脚本当前不能复现入库画（`source.png` 重采样与图标文件有差异）⇒ 重生成前先目测确认设计源。
- **无代码签名**：自动发布不解决 SmartScreen / 杀软误报；Release 说明与 README 仍需保留"未签名、开源可核对"的口径。
- **发布资产不含 `configs/`、`data/`**：zip 只放 exe 与 README；用户数据不入包。

## 分支处理（UI 大改，沿 CapsulePulse 系列）

> **APP 回归期例外（用户定案 2026-09-26）**：PL008–PL014 直干 main 不开分支——每 PL 自验三道闸（Rust TDD / IAB 冒烟断言 / 截图比对 design 忠实）+ 一条 feat 提交推送；中间零人工目验，PL014 后用户总目视验收（问题走 FIX003）。走错单条 revert 回退，main 线性历史保持。

- **作用与应用**：长周期 UI 迭代（玻璃配方落回 ui/、实验场续调）在专属分支 `ui-1.0-feature` 进行，主线 main 期间不收中间态、保持可用；分支上每完成一个组件落点请用户浏览器目验一次
- **版本控制**：分支提交用单序列号 `ui1.0 V0.001` 起递增，标题 `<type>: ui1.0 V<序号>，<摘要>`；不占主线 V0.1.x.R 轨道，`core/Cargo.toml` 三段式分支期间冻结
- **合并办法**：用户目验 + 全量门禁通过后 `git merge --squash ui-1.0-feature` 回 main——单条提交进主线轨道（版本推进与 R 归一合并时定），正文按体例写全连带文档；**合并后分支保留归档**（用户定案 2026-09-26，覆盖旧删分支规则）：打标签 `ui1.0-final` 钉住收官点并推送，分支本地与远程原样保留、后续实验迭代沿分支继续

## 错误策略

主线：**严格抛错**——配置缺失/非法输入直接返回错误（Rust 返回 `Result` 并定义明确错误类型；TS 抛出具体 Error），不静默兜底、不降级假成功。

容错白名单（初始为空；仅产品明确允许的边界可容错，**新增容错须先在此登记**，写明场景、降级行为与理由三要素）：

- **焦点联动材质切换失败维持前态**（PL001.3 登记，2026-09-17）：场景——**板开合驱动的系统背板切换**（`glass_backdrop::set_backdrop`，PATCH002.60 起口径）失败（DwmSetWindowAttribute 非零）或 window-focus 事件发送失败（事件自 `.60` 起只驱动前端纱态）；降级行为——错误落诊断日志（`data/todo.log`），材质/纱态维持切换前状态；理由——材质为纯装饰层，运行时焦点事件不可中断主流程，下次焦点切换自动重试自愈（沿 CapsulePulse FIX003.7 同款先例）。**〔复活在用〕2026-09-29 玻璃定案回归焦点联动（SYSTEMBACKDROP 系统背板版），背板切换失败落日志维持前态即本条行为；2026-09-28 曾随 DWM 材质移除标记失效，登记沿革留存**
- **全屏监视轮询失败维持置顶态**（PL003.3 登记，2026-09-17；FIX010.4 扩围）：场景——全屏让位后台线程的 Win32 轮询（GetWindowRect/GetMonitorInfoW）失败或前台窗句柄为空，及设置锁失败读不到 always_on_top；降级行为——错误落日志（失败态翻转时只报一次防刷屏），跳过本轮让位/恢复判定，置顶态维持不变，下轮轮询自动重试；理由——让位为体验增强层，轮询/锁失败不该抖动常驻行为，更不可假定置顶开后继续行动（恢复臂会把用户已关的置顶违意打开），恢复正常后自动收敛。
- **窗口设置文件不存在回默认位**（PL003.4 登记，2026-09-17）：场景——首启或用户删除 configs/config.json，载入 NotFound；降级行为——返回默认落位（主屏右上距边 40px，V0.2.0.0 由右下改右上）不报错；理由——首启无设置文件是正常态而非错误，回默认即"开箱即用"；JSON 损坏等其余错误仍严格报错不在此列。
- **窗口位置保存失败不阻断关闭**（PL003.4 登记，2026-09-17）：场景——关闭窗口时读取/保存 config.json 失败；降级行为——错误落日志，关闭照常进行；理由——退出意图优先，位置丢失代价小（可再拖一次），不能因保存失败把用户困在应用里（沿 Pulse"退出前落库失败仍退出"先例）。
- **设置文件越界 max_bubbles 静默钳制**（FIX003.8 登记，2026-09-28；FIX008.5 措辞收窄；**FIX013.2 扩围 theme 字段**，2026-10-04）：场景——config.json 为用户可手改的明文，max_bubbles 字段为**可解析为 u32 的越界整数**（<1 或 >20），及 theme 字段为**可解析为 u8 的越界整数**（>2）；负数/浮点/字符串等 serde 不可解析形态不属本条，归严格报错主线（JSON 解析失败启动退出非零）。降级行为——加载点经共享钳制函数（settings::clamp_max_bubbles / settings::clamp_theme）静默收敛到 1/20 边界与 0（跟随系统），不报错不崩；理由——配置非法不该崩常驻应用，钳制与设置板步进及命令层写路径同规（读写两路径单一来源）。
- **关闭时设置锁中毒跳过保存**（FIX003.8 登记，2026-09-28）：场景——CloseRequested 时 AppContext.settings 锁中毒（持锁线程 panic 后遗症）；降级行为——跳过位置与上限保存落日志（锁中毒 Debug 串），关闭照常进行，磁盘现值不动；理由——以默认值透传保存会静默覆盖用户已存 max_bubbles（数据回退），跳过的代价（位置回默认位）小于覆盖真实设置。
- **config.json 气泡热键非法静默回默认**（PL015.2 登记，2026-09-30）：场景——用户手改 config.json 的 bubble_hotkey 字段为解析器不认的组合；降级行为——加载点 hotkey::parse 失败静默回默认 Ctrl+Alt+C 落日志，不报错不崩；理由——配置非法不该崩常驻应用，与 max_bubbles 越界钳制同规（读写路径同源规范化）。
- **气泡热键解析/注册失败不阻断启动**（PL015.5 登记，2026-09-30；FIX013.11 扩围并发接管变体，A013 补登记 2026-10-04）：场景——启动时热键 parse 失败或 RegisterHotKey 失败（组合被其它程序占用）；降级行为——落日志继续启动，快捷键不可用但其余功能不受影响；设置板改热键重注册失败则回滚旧热键落库并红字提示（可见回退）；**并发变体（FIX010.6 行为面）**——回滚前复核当前落库值，被后发轮接管（代际失配致本线线程自灭）则放弃回滚落库（保守不动作，磁盘现值不动），锁再失败同样保守放弃；理由——热键是增强入口，缺失不伤主流程，占用属环境冲突应显形于设置板而非崩溃，放弃回滚防旧值覆盖后发轮已落库新值。
- **关窗时白板 flush 失败仍关闭**（FIX004.19 登记，2026-09-30）：场景——关窗请求触发前端白板强制落库（T 腿 onCloseRequested → flush）时 `blocks_save`（board 域；原 `whiteboard_save` 已随 PL028 块模型更名）失败（库锁/IO），或 webview 卡死致 T 腿事件不可达；降级行为——错误落日志（flush 内部置错误行），窗口照常销毁（≤800ms 防抖尾巴丢失），Rust R3 腿 600ms 超时强关独立兜底（T+R3 双腿，探针实测 .temp/close-probe/）；理由——退出意图优先，沿"位置保存失败不阻断关闭"（PL003.4）先例，尾巴丢失代价小于把用户困在关不上的应用里。
- **守候线程 WATCH 锁中毒恢复取值**（FIX005.14 登记，2026-10-01；FIX009.11 扩围）：场景——预览显隐守候线程或托盘事件处理持 WATCH 锁 panic（锁中毒后遗症），及热键线程对 ON_HOTKEY 回调锁的写入（set_on_hotkey）与读取（消息循环回调分发）遇锁中毒；降级行为——`into_inner` 恢复取值继续跑（内部数据 panic 前已完整写入，不丢弃；ON_HOTKEY 回调仅 spawn 期写入一次，毒化前后值等价），状态机下一拍自愈；理由——显隐守候与热键分发是常驻增强层，锁中毒不该挂死托盘交互与热键响应，沿"焦点联动材质切换失败维持前态"（PL001.3）同款恢复式先例。
- **托盘菜单读设置锁失败按默认关**（FIX005.14 登记，2026-10-01；V0.2.0.0 缺省改关后回退值与措辞同步——原"按默认开取 true"）：场景——tray.rs snap_current/top_current 读 AppContext.settings 锁失败（中毒）；降级行为——静默取 false（缺省关）继续勾选翻转，下次事实源读取纠正；理由——托盘构建缺省语义即 serde default（V0.2.0.0 起为关），错读只影响一次取反方向且自愈，与"设置文件越界 max_bubbles 静默钳制"（FIX003.8）同规。
- **吸附动作读设置锁失败跳过吸附**（FIX006.14 登记，2026-10-02）：场景——lib.rs snap_if_needed 读 AppContext.settings 锁失败（中毒）判 snap_to_edge；降级行为——回 false 跳过本轮吸附落日志，下轮 Moved 重试自愈；理由——与上方 snap_current 回 false 方向一致（V0.2.0.0 缺省改关后两侧同为保守不动作），此处 false 只影响"是否吸附"这一动作，snap_current 的 false 只影响勾选框显示（与缺省一致），两侧均为自愈面且互不污染对方语义。
- **偏好广播读设置锁失败跳过广播**（FIX008.12 登记，2026-10-03）：场景——settings_set_* 落库后 emit_prefs_changed 读 PrefsSnapshot 锁失败（中毒）；降级行为——落日志跳过本次广播，设置板/托盘菜单勾选态滞后一次刷新，下次任意设置操作重新广播自愈；理由——广播是同步增强层，锁中毒不该阻断设置主流程（沿"托盘菜单读设置锁失败按缺省"FIX005.14/"吸附动作读设置锁失败跳过吸附"FIX006.14 同族先例）。
- **清单/气泡变更广播 emit 失败跳过广播**（FIX013.10 登记，2026-10-04；bubble-changed 为同构穷举扩围，PL016.1 既有"热键反馈静默"定案一并入册）：场景——命令层 emit_todo_changed（commands/todo.rs 变更命令）与 bubble-changed 发送（commands/bubble.rs 捕获收尾）的 tauri emit 失败；降级行为——错误落诊断日志（`data/todo.log`），本次跨窗刷新缺失，发起窗自身刷新链路（组件时序/300ms 主拍）不受影响，下次任意变更重新广播自愈；理由——广播是同步增强层，emit 失败不该打断用户操作主流程（沿"偏好广播读设置锁失败跳过广播"FIX008.12 同族先例）。
- **详情图文件删除失败不阻断**（PL027 登记，2026-10-18）：场景——详情块图片引用归零后的 `note_{…}` 文件夹删除（`storage::release_note_image`）或孤儿清扫（`storage::sweep_orphan_note_images`）失败（文件被占用/权限不足）；降级行为——错误落诊断日志（`data/todo.log`），块删除 / 条目删除 / 归档回收与详情保存照常完成，残留文件待下次清扫自愈；理由——文件残留代价小于阻断用户操作，且孤儿清扫具备自愈性（沿"删气泡删文件 best-effort"PL025 同族先例）。
- **诊断日志自身写失败静默忽略**（FIX014.22 登记，2026-10-22）：场景——`diag::append` 打开/写入 `data/todo.log` 失败；降级行为——只尝试控制台输出，不抛错、不递归记录、不阻断业务；理由——日志自身故障不得引发二次故障，且测试域已隔离（`cfg(test)` 不落真实日志）。
- **单实例对象/唤前事件失败降级**（FIX014.22 登记，2026-10-22）：场景——`single_instance` 创建 mutex / 唤前事件失败（极罕见）；降级行为——首实例放行（可能双开）或仅损失双击 exe 唤前，错误落诊断日志；第二实例唤前信号发送失败保持零副作用静默；理由——单实例/唤前是增强入口，不能把用户挡在应用外；跨会话判重已有 `ACCESS_DENIED` 分支留痕。
- **启动占位清理失败跳过**（FIX014.22 登记，2026-10-22）：场景——启动时 `degrade_pending_note_images` 失败（库锁/IO）；降级行为——错误落诊断日志，启动继续，占位块留待下次启动再降级；理由——启动清理是 best-effort 自愈层，不能因历史占位阻断应用启动。
- **启动软删除图块清理失败跳过**（2026-10-23 登记）：场景——启动时 `purge_deleted_blocks(None, None)` 失败（库锁/IO）；降级行为——错误落诊断日志，启动继续，残留软删除行/图片留待下次启动或单条目关板再清；理由——启动清理是 best-effort 自愈层，不能因历史软删除阻断启动。
- **主题/DWM 读取设置锁失败回跟随系统**（2026-10-23 登记）：场景——`settings_set_theme`、`set_board_backdrop`、`ThemeChanged` 读取应用主题时设置锁中毒；降级行为——错误落诊断日志，按跟随系统（theme=0）重声明 DWM，不阻断主题保存/开板/系统主题事件；理由——DWM 是纯装饰层，锁中毒不应阻断主流程，下次设置/开板自愈。
- **通知类事件发送失败跳过**（FIX014.22 登记，2026-10-22）：场景——`window-focus` / `drag-end` 等纯通知事件 `emit` 失败；降级行为——错误落诊断日志，本次通知缺失，状态由下一事件或前端下一拍自愈；理由——通知是主流程之外的同步增强层，不阻断窗口/拖拽/设置操作（与广播白名单同族）。

## 素材与环境陷阱

- **运行时数据不入仓库**：config.json（configs/）与数据库/日志（data/）是用户运行时数据——dev 落项目根、release 落 exe 同级，均已 gitignore（双落址，沿系列定案）；测试用临时 db 一律落 `.temp/` 或系统临时目录，禁止对真实用户数据做测试写入
- **玻璃效果平台差异**：macOS 真 vibrancy / Windows Acrylic / Linux 依赖 compositor（计划书 §2.4/§8 风险项）；当前仅 Windows 实机可验——改玻璃相关代码须注明"Windows 实机验证 + macOS/Linux 按分支逻辑推演"，不提前宣布跨平台可用
- **深浅色主题**：跟随系统；硬编码纯色会破坏主题感知，玻璃卡片用半透明 + 系统模糊适配两种主题
- **Rust 学习曲线**（计划书 §8）：状态机/存储先写纯逻辑 + 单测、小步迭代；时间相关逻辑用注入时间源测试，禁止 sleep 等真实等待；Mutex/生命周期报错及时求助不硬扛（系列 CapsulePulse 已实战一轮，经验可复用）
- **Tauri 2 ACL 静默拒**：前端能力调用（事件 listen、`data-tauri-drag-region` 拖动、invoke 等）走 ACL 白名单，未授权时**静默失效、控制台零报错**（系列案例：CapsuleRetro listen 需 `core:event`（2026-09-06）、CapsulePulse 拖动需 `core:window:allow-start-dragging`（2026-09-08），`core:default` 均不含）；权限事实源 = 构建产物 `core/gen/schemas/acl-manifests.json`；新增前端能力调用后必须 live 验证功能生效，构建绿不代表功能可用
- **Windows CI 检出换行必须由 `.gitattributes` 固定（V0.2.3.38 实证，2026-10-25）**：Windows 机器 `core.autocrlf=true` 与 GitHub Actions `windows-latest` 检出会把文本转成 CRLF，Prettier `--check` 按 LF 判定 ⇒ 全仓 95 文件误报格式错误（本地 LF 工作树无法复现）。根治 = 仓库根 `.gitattributes` 的 `* text=auto eol=lf` + 二进制显式 `binary`；改换行策略后必须 **clone 到临时目录**复跑 `prettier --check` 验证，不能只看本地工作树
- **运行中 exe 锁文件**：调试运行 capsule-todo.exe 期间 cargo build 无法覆盖产物（os error 5）——重建前先停运行实例（系列实测，2026-09-08）
- **清理编译产物分两档（2026-10-20 实测）**：① **日常用** `cargo clean -p capsule-todo`（`--manifest-path core/Cargo.toml`）—— 只删**本项目**产物、**保留依赖** ⇒ 重建十几秒 ✓；② **全量** `cargo clean` —— 依赖一并删（实测一次清掉 **29.9 GiB / 30,233 文件**：`debug/deps` 18 GB + `incremental` 5.2 GB + `build` 4 GB ⇒ target 由 **30 GB 降到 3.6 GB**），之后全量重建约 **3 分钟**（本机 dev profile）。⚠️ 清 target 前**必须先停 app**（exe 被占用会失败，同上条）
- **停旧实例后勿立即重启（≥4 秒）**（2026-10-19 自 CapsulePulse 移植；CP 两次实测复现）：`Stop-Process` 后仅约 2 秒就 `Start-Process` ⇒ 新实例 **setup 阻塞**（日志停在"待对账"一类断点；主窗已建好故 UI 照常渲染、命令层照常响应，**但启动对账那一步没跑到**）；等 **4 秒以上**重启即一切正常。⇒ dev 重启流程固定为"**停实例 → 等 ≥4 秒 → 再启动**"（充裕做法 = 顺带等到 `msedgewebview2` 子进程计数稳定）；判据以**日志断点**为准（`Responding` 字段不可靠 —— CP 实测同一次卡住态采样既有 `False` 也有 `True`）
- **DEV 基座无窗口拖拽层**（2026-10-19 自 CapsulePulse 移植 + **CT 实况核查**）：`ui/src/dev/mock-invoke.ts` 只有**命令 mock**（`handlers` 路由表 + 假 internals），`plugin:window|start_dragging` 走 plugin 分支返回**安全假响应** ⇒ **不会真拖**。凡与**窗口拖拽**相关的问题（原生拖拽循环的焦点抖动、拖拽期材质/纱态、拖拽把手点击截胡）在 DEV 基座**必然复现不出** ⇒ 四步实测全绿也判不了通过，**必须 live 实机验证**；DEV 只用来验前端状态与渲染（与"构建绿 ≠ 功能可用"同一条纪律）
- **原生窗口拖拽会给出成对 `Focused(false/true)` 抖动**（PATCH002.61 登记，2026-10-19）：系统拖拽循环期间窗口会**先失焦再回焦**——凡由"焦点"驱动的观感（分态纱 `.focused`、`.60` 起按需挂摘的系统背板）都会被**误摘再挂** = "磨砂闪烁" ✗。修法 = 拖拽前（`startDragging()` **之前**）置"拖拽中"标记、拖拽期视作仍聚焦，Rust 在真拖动收场发 `drag-end` 解除（含 10s 安全阀防事件丢失）；**新增任何"焦点驱动"的观感都必须接入该标记**，否则必现闪烁
- **向系统 API 传结构体：尺寸 / 对齐 / 保活三查**（PATCH002.64 实证，2026-10-20）：给 Win32 传 `SECURITY_ATTRIBUTES` + `SECURITY_DESCRIPTOR` 时，曾把 **x64 的 40 字节 `SECURITY_DESCRIPTOR` 塞进 20 字节缓冲** ⇒ `InitializeSecurityDescriptor` **越界写**、写坏紧邻结构 ⇒ `CreateMutexW` 返回 **`ERROR_NOACCESS`(998)**（"无效的内存位置访问"）。**三查**：① **尺寸** —— 一律 `size_of::<T>()` 或定宽数组（`[u64; 5]` = 40B），**不要**信 `*_MIN_LENGTH` 一类宏；② **对齐** —— 按指针对齐（`#[repr(C, align(8))]` 或 `u64` 数组）；③ **保活** —— 传出的裸指针必须活到调用返回（栈局部够用；跨语句 / 跨线程用 `Box` 持有，地址稳定）。**诊断提示**：`ERROR_NOACCESS` 几乎总是**指针或结构布局**问题，**别先怀疑"API 语义要求"**（本次误判为"绝对 SD 须 `MakeSelfRelativeSD`"，被系列项目 CapsulePulse 的稳定实现反证）；另 **托管探针（PowerShell / C# P/Invoke）不能作为这类问题的证据** —— 越界写在堆余量下常常"成功"，实测 SD=40/24/20B × nLength=24/16/12 六组全部返回有效句柄，正是 UB 的假象 ✓
- **旧库首次启动自动迁移并备份**（PL028，2026-12-06）：`note_blocks` / `bubbles` / `whiteboard` → `blocks` 多态表；迁移前写 `data/todo.db.bak-<stamp>`，迁移失败严格报错退出、不静默建新库；确认数据无误后可手动删除备份。真实库副本探针：40 note 块 + 6 气泡 44 块 + 白板 20 块，二次打开幂等。
- **验证禁止更改电脑系统设置**：live 验证一律以系统当前态进行；禁止为验证去切换主题、动画效果（reduced-motion）等系统设置——替代手段 = 代码走查确认退避/令牌规则在位 + 用户日常使用复核（系列定案，2026-09-13）
- **dev 无 HMR**：`beforeDevCommand = npm run build:diag`、`frontendDist = dist`（静态产物）——改前端后必须重启 `npm run tauri:dev`（其 beforeDevCommand 会重跑诊断构建）才生效，热更不存在（系列实测，2026-09-13 CapsulePulse）
- **tauri emit_filter 对 JS 监听无效**：tauri 2.x `match_any_or_filter` 语义（listener.rs:306）= JS `listen()` 缺省 target Any **恒通过无视 filter**——想"广播排除某窗"用 emit_filter 是无效的（FIX005.5 踩坑、A006 P2-1 实证），正确方案 = 载荷携带发起窗 label、前端自判早退（FIX006.1 落地形态）
- **Vue 生命周期钩子仅 setup 同步上下文生效**：onMounted/onUnmounted 等在异步回调或嵌套函数内注册会被静默忽略（生产无警告）——FIX005.26 曾把 onUnmounted 嵌套进 onMounted 回调 = 防护恒失效（A006 P2-4 实证）；需要在"挂载后"响应卸载时，把标志声明在 setup 层、置位放顶层 onUnmounted
- **Windows 杀软误报**：开发期单文件 exe 可能被误报，调试用绿色版形态
- **PowerShell 中文编码**：见"代码约定"同名额
