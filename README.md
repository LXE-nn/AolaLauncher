本登录器非官方工具、与百田无关、仅供个人学习与兼容性研究、请勿商用与作弊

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

