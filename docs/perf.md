# ClipRust 性能记录

## 执行顺序

每项独立验收、保存数据和截图、提交并推送，完成后才进入下一项。保留悬停预览、右键菜单、Win+V、收藏和置顶。

| 阶段 | 工作 | 验收 |
| --- | --- | --- |
| P1 | 只测 v0.1.10 基线 | 5000 / 100000 条，首帧、可见/隐藏内存、隐藏 CPU、再次唤出、搜索 |
| P2 | 精简行模型、第一页缓存、变更通知、keyset 分页 | 100000 条首屏约 50 行、20 次复制零查询、页边界及隐藏回收 |
| P3 | 后台只读搜索、代际淘汰和分页 | 100000 条首次结果耗时和输入帧时间 |
| P4 | 去掉隐藏/失焦轮询，缓存时间，限制悬停读入 | 隐藏 CPU 60 秒和静止时的重绘频率 |
| P5 | 映射字体或等效减小字体私有内存 | 与 P1 比较 Private Bytes |
| P6 | 后台首次清理和 SQLite 连接、时间索引优化 | 100000 条首帧、SQL 查询计划 |
| P7 | wgpu 与 glow、AccessKit 实测对比 | 内存、体积、首帧、透明和边框、明确保留方案 |
| P8 | 隐藏后一次工作集收缩实验 | 收缩效果、唤出低于 100 ms 才保留；最终汇总发布 |

## 基线（P1）

| 指标 | 5,000 条 | 100,000 条 |
| --- | ---: | ---: |
| 启动到第一帧 (ms) | 743.34 | 989.29 |
| 显示：Working Set (MiB) | 533.67 | 570.55 |
| 显示：Private Bytes (MiB) | 521.27 | 561.63 |
| 隐藏 60 秒：Working Set (MiB) | 533.45 | 570.40 |
| 隐藏 60 秒：Private Bytes (MiB) | 521.15 | 561.50 |
| 隐藏期间 CPU 增量 (ms) | 58640.63 | 58937.50 |
| 隐藏实际采样间隔 (ms) | 60010.91 | 60014.15 |
| Win+V 到首帧 (ms) | 300.33 | 300.63 |
| 搜索到结果绘出，含防抖 (ms) | 582.83 | 575.08 |

硬件：Intel Core Ultra X7 358H（16 核 / 16 线程）、Intel Arc B390、约 31.5 GiB 可用物理内存；Windows 11 Insider Preview build 28120。
每档取一次完整样本；5,000 条的搜索在同配置、同哈希的另一个试验进程中补测。10 万条首帧重测在 HWND 可见后用不激活的置顶排除遮挡；首次画面探针超时不作为性能数值。
正式 ClipRust 已恢复。数字表上面的秒级等待全部来自真实桌面，Process Explorer 截图是在同一哈希、同一独立配置上补拍的可见状态（截图 PID 与计时样本 PID 可以不同，表格以 PowerShell 取样为准）。

本地证据（未提交含本机账户名的窗口截图）：

- 测试输出：dist/perf-fixtures/benchmark-output.png
- 5,000 条 Working Set / Private Bytes：dist/perf-fixtures/5000/process-explorer.png，截图 PID 86704
- 100,000 条 Working Set / Private Bytes：dist/perf-fixtures/100000/process-explorer.png，截图 PID 78820
- 原始实测记录：docs/perf-baseline-v0.1.10.json

隐藏阶段分别使用约 97.7% / 98.2% 的一个逻辑核，且工作集几乎未下降。此结论对应本次真实样本，还未推断具体唤醒源。

### 测量口径和复现

- 基线二进制：v0.1.10，SHA-256 `94e056bac6d7670d18528563766571f6aabba4108de1206215d263889ba7bd92`。P1 不修改程序源码。
- 两份固定合成数据分别为 5,000 条（3,387,392 字节）和 100,000 条（68,145,152 字节），包括普通、收藏和置顶记录。独立配置停用剪贴板监听，避免将真实内容带入测试；隐藏行为由 Win+V 控制。
- 首帧与唤出计时以合成桌面上出现首条选中高亮条为结束，不把 HWND 创建当作画出。8 ms 轮询加上屏幕取样开销，记录原始结果。
- 内存用 Get-Process 的 WorkingSet64 和 PrivateMemorySize64；隐藏 CPU 用 TotalProcessorTime 的差计量，实测取样间隔单独记录。
- 搜索输入确定不匹配的词 `P1NeedleNoMatch`；从发送 Unicode 键入到屏幕显示结果，包含现有 150 ms 防抖。P3 另记录防抖结束后到结果的耗时，避免把这两种口径混用。
- `pwsh -File docs/perf-baseline.ps1 -Mode Seed -Count 5000` 生成一份试验库（100000 同理）。`-Mode Check` 只编译取样助手，不发送输入；`-Mode Measure -Count 5000` 进行真实桌面测量，现有 ClipRust 正在运行时会拒绝启动，不会自行结束它。搜索若因焦点失败，可在同一哈希和配置下用 -Mode Search 单独补测。
- 只读 SQL 预检（无匹配词，7 次中位数）：5,000 条 3.06 ms；100,000 条 67.51 ms。此数据不含输入、防抖、Rust 查询结果处理或绘制，不能替代 P1 的 UI 搜索数据。

## P2：列表分页与增量缓存

| 指标 | 5,000 条 P1 → P2 | 100,000 条 P1 → P2 |
|---|---:|---:|
| 默认视图首屏保留记录 | 5,000 → 50 | 100,000 → 50 |
| 可见 Working Set（MiB） | 533.67 → 543.16 | 570.55 → 530.71 |
| 可见 Private Bytes（MiB） | 521.27 → 519.39 | 561.63 → 517.46 |
| 启动到首帧（ms） | 743.34 → 1093.03 | 989.29 → 942.49 |
| 隐藏约 60 秒 CPU 时间（秒） | 58.64 → 58.95 | 58.94 → 未取到 |

候选程序 SHA-256：`13fe1ef7cb70d2410fa45378e40aa4729b800140de3ed1072e18e790077bad68`。同等规模的独立合成库，每档单次样本；5,000 条首帧变慢，重复测量后再判断趋势。5,000 条在唤出计时处超时，100,000 条在隐藏计时处超时；两档 Win+V 唤出及搜索的对照时间均缺测。正式程序已恢复。

验收：
- 通过：两个独立库的原生窗口启动日志均显示 `cached=50 capacity=64`。
- 通过：独立 Windows 剪贴板上的 20 次跨进程复制产生 20 条新记录，新增 SELECT 为 0，默认缓存维持 50 条。
- 通过：分页自动测试遍历 2,000 页、10 万条记录，严格有序且无重复；另有虚拟列表绘制测试覆盖触底加载。
- 通过：10 万条分页测试执行隐藏所用的回收逻辑后，Vec 容量由 131,072 降到 50。
- 通过：置顶和普通记录交界、时间戳并列、取消置顶后继续分页均有自动测试；悬停、右键和现有快捷键分发通过回归测试。常规测试 34 项通过；隔离原生测试 8 项通过。Clippy 和 Release 构建通过。

本地截图：`dist/perf-p2/test-output.png`、`dist/perf-p2/5000/process-explorer.png`、`dist/perf-p2/100000/process-explorer.png`。实测原始记录：两档目录下的 `measurement.json`。

## P3：后台搜索与异步分页

界面保留旧结果，150 ms 防抖结束后提交新请求。后台线程独占 SQLite 只读连接，以世代号淘汰过期回复，首页和后续页均最多 50 条；后续页沿用 keyset 游标。搜索不会占用 UI 写连接。前台输入和查询中的记录更新各自独立，查询期间发生写入时会重取受影响的快照。

10 万条合成库，Release 后台从提交到接收（每个词 7 次，含连接启动样本，不含防抖及屏幕合成）：

| 查询 | 命中页大小 | 中位数 (ms) | 范围 (ms) |
|---|---:|---:|---:|
| `Fixture` | 50 | 0.52 | 0.42–1.28 |
| `10000` | 2 | 30.15 | 28.89–44.94 |
| `P1NeedleNoMatch` | 0 | 29.89 | 28.86–31.77 |

同一规模下，egui 逐字符输入的 21 帧均保留旧列表，最长一次布局和绘制命令生成为 1.01 ms（不含 GPU 合成）。Windows 桌面在无匹配词上另用屏幕像素确认结果；须将该端到端时间与后台查询时间分开观察。

- 本地证据：`dist/perf-p3/test-output.png`、`dist/perf-p3/100000/search-window.png`。
- 复测：设置 `CLIPRUST_P3_FIXTURE` 为独立夹具的数据库目录；分别运行 `cargo test --release --locked p3_search_fixture_timings -- --ignored --nocapture` 和 `cargo test --locked p3_input_frames_while_search_is_pending -- --ignored --nocapture`。实机取样用 `docs/perf-baseline.ps1 -Mode SearchOnly -Count 100000`，并指定独立夹具和候选 EXE。

### Windows 桌面验收记录

防抖重调度后的候选 SHA-256：`c975c532bee4ef9cca3be5fa389996e97b1e0dea861b09963f8175f1d3177aed`。
10 万条、无结果词 `P1NeedleNoMatch`：P1 输入到画面为 575.08 ms，P3 该样本为 631.56 ms（防抖修正前 856.56 ms）。应用日志中，最后一批文本输入后 152.03 ms 提交查询，超出目标防抖约 2.00 ms；提交后 51.84 ms 应用结果。应用报出结果后，当前屏幕像素探针晚约 357.49 ms 才观测到变化。待用低开销探针复查这段延迟；桌面首页 50 ms 验收仍未通过。

实机证据：`dist/perf-p3/100000/search-only.json`、`search-window.png`、`process-explorer.png`。正式实例已恢复。

截图 PID 7264 拍于无结果全库搜索完成后：Private Bytes 536,916 KiB（524.33 MiB）、Working Set 613,272 KiB（598.90 MiB）。取样时点与 P1 可见静置不同；搜索读取的文件映射页会计入工作集。

同一候选改用单次 BitBlt 探针复测：从输入发出到检测到绘制为 281.88 ms；末批输入至提交约 154.37 ms；提交至应用 45.24 ms，提交至屏幕探针约 59.38 ms，仍比 50 ms 门槛高约 9.4 ms。两类探针不直接用于计算提速比例。原 GetPixel 样本另存为 getpixel-search-only.json；BitBlt 结果存为 search-only.json。

进一步加速候选在稀疏首页扫描时先用 SIMD 字面量匹配排除确定无匹配的记录，余下行仍由原参数化 LIKE 判定。预筛选 Release 验证：无结果词中位数 11.06 ms、稀有词 11.89 ms；中文、emoji、大小写、百分号、下划线、反斜杠及含 NUL 的兼容测试通过。待最终候选桌面复测。

最终 Release 候选 SHA-256：c309ee1d4409365442f94ec117834d2a69a9c619d402d650bddf9dbc0c62497e。最终 Release 夹具复核（每词 7 次）：常见词中位 0.66 ms、稀有词 11.21 ms、无匹配 10.78 ms；21 帧逐字符输入的 egui 帧最长 0.14 ms。最终回归 36 通过、10 项按条件跳过（两项 10 万条夹具已单独通过）。截图：dist/perf-p3/final-test-output.png。

最终源码在独立 Windows 窗口站的 8 项原生回归全部通过（剪贴板纯文本转换、20 次外部复制零额外 SELECT、原生光标定位和八方向拖拽等），原始输出：dist/perf-p3/final-isolated-tests.txt。

### P3 最终桌面复测

同一最终候选（SHA-256 `c309ee1d4409365442f94ec117834d2a69a9c619d402d650bddf9dbc0c62497e`），10 万条，独立冷启动，查询为 `P1NeedleNoMatch`。

| 探针 | 提交查询到可见结果（ms）| 中位数（ms） |
|---|---|---:|
| BitBlt，8 ms 轮询 | 50.30、50.64、33.95、50.86 | 50.47 |
| BitBlt，1 ms 轮询 | 34.37、54.73、29.65 | 34.37 |

1 ms 探针下观察到的输入到画面时间（含防抖）为 223.94、252.28、249.06 ms；应用收到结果为 23.04、23.83、24.17 ms。最终桌面样本的中位数通过 50 ms 门槛；仍有一帧为 54.73 ms，不宣称最坏时延低于 50 ms。截图和实测原始数据在 `dist/perf-p3/100000`，正式 ClipRust 已恢复。

## P4：隐藏时 CPU 和可见刷新

第一轮只移除应用自身的隐藏重绘和 100 ms passive 轮询，隔离的 10 万条样本在隐藏 60.01 s 内没有 UI update，CPU 却仍增加 58.92 s（216,806,106,095 cycles）；可见 65.37 s 的分钟边界则出现 6 次集中 update。单看 UI 更新次数会漏掉隐藏事件循环问题。

本地 eframe/winit 路径分析：eframe 期限到时切入 Poll 并请求窗口 redraw；Windows 对不可见 HWND 可以不投递通常的 WM_PAINT，因而缺失让该事件循环回到 Wait 的回调。下一候选将应用期限移到随窗口隐藏取消的原生定时器，隐藏转场或收到外部事件时投递一条可达的窗口消息，验证实际 CPU 和帧数，而非仅验证没有绘制。

追加诊断：可取消定时器和一次显式窗口消息仍未消除原框架的隐藏忙循环，隐藏 60.00 s 增加 58.67 s CPU。已把 eframe 0.33.3 固定为项目内的原版发布源码，只在 Windows 没有下一次有效重绘期限时恢复 Wait，并保留上游双许可证。修正版首次实测隐藏 60.00 s CPU 增量 0.00 ms、Cycles Delta 26,723,135、UI update 为 0，Win+V 可以再次唤出。该次可见样本同时进行桌面自动化观察，分钟边界后出现密集更新，因此另跑无人观察的可见样本确认每秒峰值。

### 最终验收（10 万条，无桌面控件观察）

候选 SHA-256 `a93939d70b4c99e2aec218decd40de027c6d897eee1145cb15cd25523af06058`。

| 指标 | 早期 P4 候选 | P4 最终 |
|---|---:|---:|
| 隐藏约 60 秒 CPU 时间 | 58.92 s | 0 ms（系统计数精度内） |
| 隐藏约 60 秒 Cycles Delta | 216,806,106,095 | 909,336 |
| 隐藏约 60 秒 UI 更新 | 0 | 0 |
| 可见静置 65 秒 UI 更新 | 6 | 1 |
| 可见静置单秒更新峰值 | 6 | 1 |

最终候选隐藏时 Working Set 531.39 MiB，Private Bytes 518.24 MiB；P1 对应为 570.40 MiB 和 561.50 MiB。可见静置峰值以无人操作样本为准；含桌面控件观察的样本单独保留。CPU 为 Windows 进程时间差，Cycles Delta 为 `QueryProcessCycleTime` 的差值，不表示 CPU 周期绝对为零。

- Win+V：隐藏采样后成功唤出；鼠标外部点击与前台变化走消息或 WinEvent，移除 100 ms 轮询。前台目标随唤出保存；置顶状态下执行粘贴时仍重新核实目标。
- 行相对时间按分钟缓存。测试覆盖时间戳变化、语言切换和超过一分钟。悬停查询限制 4,096 个 Unicode 字符，复制仍可取全文。
- P3 搜索回归：同一候选提交到画面 36.83 ms，含输入及防抖 258.12 ms。38 项常规测试、8 项隔离原生回归、Clippy 和 Release 构建通过。
- 实机原始记录：`dist/perf-p4/100000/idle.json`、`search-only.json`。截图：`dist/perf-p4/test-output.png`（含周期差）、`dist/perf-p4/100000/unattended-hidden-process-explorer.png`（隐藏时工作集和私有内存）、`search-window.png`。正式实例已恢复。

## P5：系统字体使用文件映射

三个系统字体共 32,923,092 字节（31.40 MiB）。`memmap2` 使用只读、拒绝写入与替换的文件句柄，每件字体最大映射 64 MiB；三个映射由进程级 OnceLock 持有，egui 字体数据借用静态切片。字体缺失、无法映射时保留 egui 默认字体，图标族也有内置回退。Windows VirtualQuery 测试验证字节位于 MEM_MAPPED，且 egui 使用同一指针；字形测试覆盖中文、emoji 和设置、置顶、收藏图标。不需要复制字体进安装包。

原 epaint 对 `Cow::Owned` 字体构造 FontVec 时还克隆一次字节；从静态切片构造 FontRef 可避免这两份私有堆副本。实际量级由以下进程样本验证。

相同 100,000 条隔离合成库、同样字体内容和窗口配置，按 P4/P5/P5/P4 顺序启动；首帧后等待 2 秒，每次每隔 250 ms 取样，共 7 次并取中位数。P4 EXE SHA-256 `a93939d70b4c99e2aec218decd40de027c6d897eee1145cb15cd25523af06058`；P5 为 `191b5aeab8d1afc1e89c0199c33451af3f1fd528de3ebdd982bf7333e8500a7e`。

| 样本 | Private Bytes (MiB) | Working Set (MiB) | 首帧 (ms) |
|---|---:|---:|---:|
| P4a | 517.95 | 530.99 | 1334.48 |
| P5a | 456.38 | 480.45 | 1025.38 |
| P5b | 454.87 | 467.91 | 764.55 |
| P4b | 517.47 | 530.64 | 791.55 |

两次采样的中间值：Private Bytes 约 517.71 → 455.63 MiB，下降 62.09 MiB（约 12%）；P1 10 万条可见基线为 561.63 MiB，累计下降约 106 MiB。首帧取样波动较大，不从这两组数据单独推断字体对启动时间的贡献。对照界面的中文、两种 emoji 与工具栏、置顶图标外观一致；记录相对时间随取样时间变化。

- 40 项常规测试、Clippy 与 Release 构建通过。正式 ClipRust 已恢复。
- 本地证据：`dist/perf-p5/test-output.png`；`dist/perf-p5/100000` 下的 P4a/P5a 窗口、Process Explorer 截图及四份原始 `*-visible.json`。
- 复测：`docs/perf-baseline.ps1 -Mode Visible -Count 100000`，加 `-FixtureRoot` 和 `-Executable` 指向对应合成库与候选。

## P6：后台清理与启动时间

首次可见 UI 构建后启动 CleanupWorker，首轮立即执行，之后每小时执行；不会等待清理才画首帧。清理返回 ID，沿用增量通知同步列表。读写、只读搜索与迁移备份连接统一配置 `synchronous=NORMAL`、`cache_size=-512`、`temp_store=MEMORY`，保留 WAL。Release 设为 `codegen-units=1`。

打开数据库不再执行全索引聚合 `max(last_used_at)`。插入及重新使用在写语句中按普通/置顶两段分别从 `clips_order` 定位索引首条，在同一写事务内分配时间戳。实际 SQL 计划包含两次 `SEARCH ... COVERING INDEX clips_order (pinned=?)`。10 万条独立库中，热缓存单独 SQL（Python SQLite、31 次取中位数）旧聚合 4.1809 ms，两个定点查找 0.0015 ms；这组数字只说明查询算法，不替代应用首帧实测。

### 首帧试验（10 万条）

P5、P6 各四次交错启动，首帧为桌面合成出现首个选中记录，口径沿用 P1。P6 EXE SHA-256：`34cd68134bc1d0d6d9295901292d8f43c4279f9ed71faa44ee1aee98e535a384`。隔离库是 P5 的字节一致副本（SHA-256 `0c2bab6e9012aaf2d71405252a622333f3e144c689b87df302736f18e3df239c`）。

| 版本 | 首帧原值（ms） | 中位数（ms） |
|---|---|---:|
| P1 v0.1.10（原基线） | 989.29 | 989.29 |
| P5 | 1491.45、798.25、816.80、791.39 | 807.53 |
| P6 | 1088.68、731.29、722.66、726.26 | 728.78 |

P6 中位数较 P5 快 78.75 ms（9.8%），较 P1 快约 260.51 ms（26.3%）。两版首个样本都比后续慢，P6 的最慢样本仍高于 P1 单次基线；此处按全部交错样本的中位数比较。四个 P6 进程均有 `background database cleanup finished first=true` 日志。

- 通过：启动数据库初始化不执行保留清理；后台测试覆盖首轮及之后的循环、跨写入连接的排序、连接参数及索引计划。
- 通过：43 项常规测试、8 项隔离原生测试（含 20 次复制仍无额外独立 SELECT）、Clippy 和 Release 构建。正式实例已恢复。
- 本地截图：`dist/perf-p6/test-output.png`、`dist/perf-p6/100000/P6a-window.png`、`P6a-process-explorer.png`。同目录保留 P5/P6 八次原始 `*-visible.json`。复测沿用 `docs/perf-baseline.ps1 -Mode Visible -Count 100000`。

## P7：Windows 渲染后端与 AccessKit

G1 代码已使用 eframe/wgpu 并限定 DX12；仓库没有记录选用它是为了透明窗口。主界面当前为不透明设计。实机日志确认两套后端均使用同一 Intel Arc B390：DX12 与 OpenGL 3.3（驱动 32.0.101.8509），并非软件渲染假设。

同一份 100,000 条合成库，四个 Release 各启动两次，先正序后逆序；每次首帧后等 2 秒再取七次可见内存采样。下表内存和首帧为两次结果的中间值。

| 后端与功能 | EXE (MiB) | Working Set (MiB) | Private Bytes (MiB) | 首帧两次 (ms) | 首帧中位数 (ms) |
|---|---:|---:|---:|---|---:|
| DX12 + AccessKit | 9.42 | 473.13 | 454.67 | 1464.85 / 803.25 | 1134.05 |
| DX12，无 AccessKit | 9.20 | 471.38 | 454.18 | 979.13 / 997.63 | 988.38 |
| OpenGL + AccessKit | 6.30 | 93.62 | 73.33 | 815.03 / 677.43 | 746.23 |
| OpenGL，无 AccessKit | 6.08 | 92.24 | 73.25 | 938.57 / 656.76 | 797.67 |

- **主窗口效果通过。** 两个后端的边沿均为 `#26262A → #161618 → #111113`，窗口扩展样式相同；中文、emoji、工具栏、细边框和选中条一致。
- **透明探针：OpenGL 通过，DX12 未通过。** 另建 .with_transparent(true) 探针，画面边缘不填充：OpenGL 的透明区保留蓝底 `#3264C8`，DX12 的同一区域呈黑色 `#000000`；两者都保留了 `#D9913F` 单像素边线和 `#111113` 画芯。探针与主 EXE 分开构建，未影响体积对照。
- **Win+V、托盘及失焦通过。** 两个带 AccessKit 的候选实际保持原前台窗口、收到前台切换后隐藏、通过原生托盘菜单重新显示。
- **选择 OpenGL + AccessKit。** 与 DX12 + AccessKit 相比，Private Bytes 下降约 381.34 MiB，EXE 约小 33%。OpenGL 下 AccessKit 约增加 0.08 MiB 私有内存、0.23 MiB 文件大小；开启时 Windows UI Automation 枚举到 7 个引用，包括筛选控件，关闭时该次探针没有取得控件。首帧样本少且波动大，无法归因 AccessKit 会让启动变快或变慢，因此保留无障碍支持。备用 DX12 构建：`cargo build --release --no-default-features --features renderer-wgpu,accesskit`。
- 本地证据：`dist/perf-p7/100000` 的八份 `*-visible.json`、窗口和 Process Explorer 截图；`dist/perf-p7/alpha-{wgpu,glow}.png` 及 `alpha-results.json`；`dist/perf-p7-interaction/100000` 的真实交互结果。正式实例已恢复。

默认 EXE（SHA-256 33f5600c1d2218f7f30a918799fb88dbcf1027a21269c0a37e30f06598b624c5）再次实测 OpenGL、Win+V 不抢焦点、前台变化隐藏和托盘显示通过。43 项常规测试、8 项隔离原生回归、OpenGL/DX12 Clippy 与默认 Release 通过。终端汇总截图：dist/perf-p7/test-output.png。

## P8 / v0.2.0：隐藏工作集收缩与最终性能

先在 10 万条隔离库运行一次带实验收缩的构建。隐藏第 27 秒工作集约 99.45 MiB，第 34 秒约 0.66 MiB，第 60 秒约 3.34 MiB；实际记录 1 次收缩，Win+V 到屏幕显示 45.89 ms。最终版保留：同一隐藏周期达到 30 秒只调用一次 `SetProcessWorkingSetSize`，提前唤出取消待执行定时器，唤出时不主动干预工作集。工作集下降代表驻留物理页减少，私有提交内存仍由进程保留。

最终验收同用 P1 两份合成库的副本；二进制 SHA-256 `1c2b49ee33ce8d2d2bd22bef2753966f9799828ec4f553bdcc9d3ed3513ca361`。下面每档为一次端到端样本；启动仍以像素看到首帧为准。最终唤出和搜索用低开销 BitBlt 取样，P1 用逐像素读取，测量开销存在差别。搜索含 150 ms 防抖。

| 指标 | 5,000 条 P1 | 5,000 条 v0.2.0 | 100,000 条 P1 | 100,000 条 v0.2.0 |
|---|---:|---:|---:|---:|
| 启动到首帧 (ms) | 743.34 | 689.52 | 989.29 | 696.57 |
| 可见 Working Set (MiB) | 533.67 | 98.37 | 570.55 | 90.03 |
| 可见 Private Bytes (MiB) | 521.27 | 73.25 | 561.63 | 74.25 |
| 隐藏 60 秒 Working Set (MiB) | 533.45 | 3.25 | 570.40 | 3.28 |
| 隐藏 60 秒 Private Bytes (MiB) | 521.15 | 73.48 | 561.50 | 74.08 |
| 隐藏 60 秒 CPU 时间增量 (ms) | 58640.63 | 31.25 | 58937.50 | 31.25 |
| Win+V 到屏幕显示 (ms) | 300.33 | 41.85 | 300.63 | 61.14 |
| 搜索输入到屏幕显示 (ms) | 582.83 | 258.31 | 575.08 | 250.67 |

两档最终版各执行一次收缩；隐藏第 27 → 34 秒的工作集分别为 98.85 → 0.65 MiB、90.07 → 0.66 MiB，Win+V 两档均低于 100 ms，验收通过。首次搜索提交到屏幕为 18.48 / 32.09 ms，分别对应 5 千 / 10 万条。EXE 6,612,480 字节（6.31 MiB），P1 EXE 10,279,424 字节（9.80 MiB）。

全新窗口站验收：使用不存在的 APPDATA 和 LOCALAPPDATA 路径启动，生成默认配置与空 SQLite，成功初始化 UI，再捕获一条隔离剪贴板合成文本；重启后仍是同一条记录。非交互窗口站没有可用的 Shell 托盘和全局热键，实际桌面测试另已通过 Win+V，P7 通过了原生托盘显示。正式配置、剪贴板数据库目录不参与清空测试。

- 43 项常规测试、8 项隔离原生回归、Clippy 和 Release 构建通过。
- 本地证据：`dist/perf-p8/test-output.png`、`clean-start.txt`、`100000/trim-trial.json`，以及两档子目录下的 `final.json`、`final-hidden-process-explorer.png` 和 `final-search-window.png`。
- 复测：`docs/perf-baseline.ps1 -Mode Final -Count 5000`（或 100000），指定独立 `-FixtureRoot` 和版本 EXE。终端记录是 CPU、cycles 与首帧的原始依据；Process Explorer 截图辅助验证隐藏内存。
