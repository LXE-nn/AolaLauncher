# AolaLauncher

奥拉星 Flash 客户端登录器。基于 [Ruffle](https://github.com/ruffle-rs/ruffle)（Rust 实现的 Flash 播放器）的自维护分支，用原生窗口接管已停止服务的 Flash 插件，把官网的 Flash 客户端重新跑起来，并补上登录窗、窗口缩放、字体、渲染与调试面板。

## 功能

- **官方入口直取**：抓取 `aola.100bt.com/play/play.html` 中嵌入的入口 SWF，校验 SHA256，下载失败时回退到已核验的本地缓存
- **独立登录窗**：WebView2 打开官方登录页，登录会话经管道直接交给播放器，不落盘、不写注册表
- **画面适配**：等比缩放窗口、拉丁字体自动映射到中文字体、显示对象缓存与纹理过期回收，降低内存占用
- **渲染增强**：Spine / H5 宠物资源渲染，战斗演出与背景切换开关
- **开发者面板**：观察 Socket 解码后的明文指令（cookie、token、pskey 等凭据字段自动脱敏），战斗快照录制与回放
- **外观 Mod**：按形态、皮肤、海报替换宠物外观

## 下载

Releases 中的 `v0.1.0` 附件是一个压缩包，解压后**只有一个 `AolaLauncher.exe`**，双击运行。

首次启动会把运行时组件解包到 `%LOCALAPPDATA%\AolaLauncher\runtime\`（约 32MB，之后复用，不重复解包），随后拉起播放器。

## 目录结构

| 路径 | 说明 |
|---|---|
| `AolaLauncher/src/` | 启动器（Rust）：获取入口 SWF、拉起播放器、交接登录会话 |
| `AolaLauncher/login/` | 登录窗（C# + WebView2），产物 `aola-login.exe` |
| `AolaLauncher/desktop/` | 构建时由 `install.ps1` 注入 Ruffle 的补丁与模块 |
| `AolaLauncher/upstream/ruffle/` | 自维护的 Ruffle 分支，基线提交见 `ruffle-revision.txt` |
| `AolaLauncher/packaging/` | 单文件 exe 的外壳与打包脚本 |
| `AolaLauncher/assets/` | 图标资源 |

## 构建

需要 Rust 工具链、.NET Framework（`csc`），以及 `rc.exe` 或 `windres.exe`。

```powershell
cd AolaLauncher
.\build.ps1 -Profile release
```

产物输出到 `AolaLauncher/dist-release`（`xingqi-launcher.exe`、`ruffle_desktop.exe`、`aola-login.exe` 与 WebView2 依赖）。

打成单文件 exe：

```powershell
cd AolaLauncher
Compress-Archive -Path dist-release\* -DestinationPath packaging\payload.zip -Force
.\packaging\build-single.ps1
```

得到 `AolaLauncher/dist-single/AolaLauncher.exe`（需要 Python 与 PyInstaller）。

## 许可

本仓库以 **MPL-2.0** 发布，全文见 [`LICENSE`](LICENSE)。

`AolaLauncher/upstream/ruffle/` 是 Ruffle 的修改版分支，遵循原项目的 MIT / Apache-2.0 双许可，许可文本见 [`AolaLauncher/upstream/ruffle/LICENSE.md`](AolaLauncher/upstream/ruffle/LICENSE.md)。本仓库对该分支的字形替换、窗口缩放、显示缓存、Spine 渲染、开发者面板等处做了修改。
