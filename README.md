# ClipRust

ClipRust 是 Windows 本地纯文本剪贴板历史工具。它在运行期间监听复制事件，将历史保存在本机 SQLite，支持关键词搜索、收藏和置顶。默认深色、简洁单行列表。

## 下载

Windows x64 版：从 [GitHub Releases](https://github.com/yisqiu/ClipRust/releases) 下载 `ClipRust.exe`，可用同一版本的 `ClipRust.exe.sha256` 校验。覆盖升级前先通过托盘退出旧实例；配置和历史保存在下文的用户目录，位于 EXE 外。

## 使用

- 在 Windows x64 运行 `ClipRust.exe`，默认按 `Ctrl+Shift+X` 唤出。保留了自定义快捷键的旧配置仍使用原来的组合键。
- 唤出历史时保留原应用的键盘焦点；可用鼠标点选或再按唤出快捷键收起。主动点击搜索框或设置时才切到 ClipRust 输入。
- 窗口优先显示在文本插入光标下方；取不到可信的光标坐标时，从鼠标指针位置打开。靠近边缘时留在所在显示器的工作区内。
- 单击条目正文，或用上下键选择后按 `Enter`，即可自动粘贴；关闭自动粘贴时只复制。粘贴前检查目标进程和剪贴板写入标记，发生变化时取消本次自动粘贴，请确认目标后重新选择。
- `Ctrl+Shift+V` 将当前剪贴板中的文本去掉格式后粘贴到当前应用，无需打开历史。快捷键可在设置中修改。执行后剪贴板保留纯文本；没有文本时不处理。
- 系统粘贴键 Ctrl+V 保留给目标程序。监听与纯文本转换都尊重排除历史记录的隐私标记。剪贴板短暂被占用时，监听器会在约 2 秒内分次重试；如果出现新复制，优先处理最新内容。
- WPS 表格兼容：原生单元格复制后 2 秒内，若紧接着的纯文本写入只多出一行特定的 table 表头，且其余内容与原值匹配，ClipRust 会去掉该表头。值的比对忽略 WPS 行尾的一个 CRLF。保留富文本、隐私标记和其他格式，不拦截普通 Ctrl+V。修复成功时 lifecycle.log 记录 wps_plain_echo_repaired。历史来源优先使用剪贴板所有者，无法获取时回退至前台程序。
- `Ctrl+F` 聚焦搜索，`Ctrl+D` 收藏，`Ctrl+P` 置顶，`Delete` 删除，`Esc` 隐藏。
- 悬停时正文使用整行宽度，长内容在浮层中换行，不改变列表行高。右键「查看全文」可按页阅读长文本，每页最多 8 KiB，点「复制全部」可获得整条原文。收起历史窗口后释放预览，再次唤出时默认选中「全部」的首条记录。
- 顶部右侧图钉固定窗口，切换应用或点击窗口外也保持显示；右侧 × 收起历史窗口并取消固定，剪贴板监听继续运行。
- 设置页顶部显示当前版本。右键点击窗口顶部栏将宽度扩大到原来的两倍（受当前屏幕工作区限制），再次右键恢复原宽，高度保持不变。
- 修改快捷键时，可在设置中直接输入 Alt+V、Win+V 等组合键，再点「保存设置」；也可用「录制」按钮。两个快捷键需不同，且不能与其它程序已注册的组合冲突。
- 顶部左侧是全部、收藏、置顶筛选，右侧齿轮打开设置；搜索框默认收起；点顶部搜索图标、按 Ctrl+F 或在唤出的历史面板上开始输入文字即可打开。默认隐藏系统标题栏，可以在「显示标题栏」选项中切换。托盘可显示窗口、暂停或恢复监听、打开设置和退出。

## 本地文件

- 配置：`%APPDATA%\ClipRust\config.toml`
- 日志：`%APPDATA%\ClipRust\cliprust.log.*`
- 退出追踪：`%APPDATA%\ClipRust\lifecycle.log`，记录启动、窗口隐藏、快捷键和退出；不写入剪贴板内容。下次启动时会标记上次未正常结束。
- 数据库：默认 `%LOCALAPPDATA%\ClipRust\clipboard.sqlite3`

配置损坏时会备份原文件并启用默认配置。通过设置修改存储位置时会复制和校验数据库，保留原文件；若目标目录已有数据库，应用会提示并保留原配置。历史只存本机，无需账号，默认数据库为未加密的 SQLite 文件。请在复制不想留存的内容前暂停监听。应用会尊重来源程序发布的 Windows 剪贴板排除标记；没有标记的应用仍可能复制敏感文本。

窗口隐藏后不进行定时重绘；隐藏满 30 秒时，Windows 会收到一次回收进程工作集的请求。工作集下降代表物理驻留页减少，SQLite 历史和进程私有提交内存保持其原有用途。

## 配置项

| 字段 | 默认值 | 说明 |
| --- | --- | --- |
| `storage_dir` | `%LOCALAPPDATA%\ClipRust` | 数据库绝对目录 |
| `listen_enabled` | `true` | 监听文本复制 |
| `retention_days` | `30` | 0 表示长期保存（不按时间清理）；1–3650 表示保留天数。最大条数限制仍有效。 |
| `max_items` | `5000` | 100–100000 条；收藏和置顶记录优先保留 |
| `max_text_kb` | `1024` | 1–10240 KB，超过限制的文本跳过 |
| `ignore_blank` | `true` | 忽略纯空白 |
| `autostart` | `false` | 开机登录后运行；在设置页保存以更新 Windows 自启项 |
| `auto_paste` | `true` | 选择后自动粘贴 |
| `hotkey` | `Ctrl+Shift+X` | 允许 Alt、Ctrl、Shift、Win 组合修饰键，搭配 A–Z、0–9 或 F1–F24；实际注册受系统和其他程序占用限制 |
| `plain_paste_hotkey` | `Ctrl+Shift+V` | 全局纯文本粘贴快捷键，可在设置中重新录制 |
| `theme` | `dark` | `dark` / `light` |
| `language` | `zh-CN` | `zh-CN` / `en` |
| `hide_on_blur` | `true` | 主窗口失焦时隐藏 |
| `show_title_bar` | `false` | 使用系统标题栏 |
| `window` | 520 × 560 | 自动记录普通窗口的尺寸和坐标；宽 320–3840，高 300–2160，坐标可省略 |

首次界面构建后，清理在线程后台立即运行一次，之后每小时运行。收藏和置顶记录不受自动清理影响。剪贴板通知提供的是当时可读取的内容；源程序无间隔地持续覆盖时，某些中间值可能来不及读取。支持纯文本，图片和文件尚未纳入历史。

## 构建

在 Windows x64 安装 Rust MSVC 工具链与 Windows SDK 后运行：

```powershell
cargo test --locked
cargo clippy --locked -- -D warnings
cargo build --release --locked
```

可执行文件位于 `target/release/cliprust.exe`。默认使用 OpenGL（glow）渲染，保留 Windows 无障碍访问；SQLite 随程序构建。需要 DX12 时可使用 `cargo build --release --locked --no-default-features --features renderer-wgpu,accesskit`。性能测量口径和实测见 [性能记录](docs/perf.md)。文本光标分层定位参考 [WinShun TextCaret](https://github.com/LingCore/WinShun/blob/23241fdfa6e6943f3c851322af8585f1f64bf560/src/app/platform/TextCaret.cpp) 的实现思路。

### v0.2.19 管理员兼容模式

默认以普通权限运行。管理员终端内无法粘贴时，可在托盘菜单或权限提示栏点击“重启为管理员模式…”，由 Windows 显示 UAC 授权。请使用同一用户授权。取消时保留原实例；同意后整个 ClipRust（包括剪贴板监听）以管理员权限运行至退出。无需此权限时从托盘退出，再正常启动。程序不会改写开机启动权限或其他软件的设置。

授权后返回原输入框，重新唤出并选择条目；不重放上次内容。CC Desk Tunnel 等终端、浏览器、WPS 分别等待焦点稳定至少 90、50、80 ms，其他程序 30 ms。使用一次 Ctrl+V，目标或剪贴板变化时取消。目标需支持 Ctrl+V。日志记录 runtime_mode、profile 和发送结果，不保存按键内容。发送成功仅说明 Windows 已接收事件。

### v0.2.18 目标窗口权限提示

唤出时检查目标进程权限。目标以管理员身份运行或拒绝权限查询时，显示提示并在 lifecycle.log 记录 paste_permission。AccessDenied 仅表示查询被拒绝，仍保留原有单次粘贴尝试。遇到点击只复制时，可手动 Ctrl+V；建议让目标程序和 ClipRust 都以普通权限启动。修改兼容性设置后需完全退出目标程序再重新启动。

### v0.2.17 历史粘贴诊断

单击或回车后，由后台线程等待原应用及原输入焦点恢复、修饰键松开，再复验剪贴板并发送一次 Ctrl+V。若前台切换或剪贴板变化则取消，避免误贴。lifecycle.log 中 history_paste 记录触发方式、目标进程、等待状态、发送数量及结果；不写入剪贴板正文和窗口标题。input_sent 表示系统接收了按键，目标应用是否插入文字仍需实际确认。
