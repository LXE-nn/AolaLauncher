# AolaLauncher

奥拉星 Flash 客户端登录器，基于 [Ruffle](https://github.com/ruffle-rs/ruffle)（Rust 编写的 Flash 播放器）。

## 目录结构

| 路径 | 说明 |
|---|---|
| `src/` | 启动器主程序（Rust），产物为 `xingqi-launcher.exe` |
| `login/` | 登录窗（C# + WebView2），产物为 `aola-login.exe` |
| `desktop/` | 构建时由 `desktop/install.ps1` 集成进 Ruffle 的补丁与模块 |
| `upstream/ruffle/` | 自维护的 Ruffle fork，基线版本见 `ruffle-revision.txt` |
| `assets/` | 图标资源 |

## 构建（Windows）

需要 Rust 工具链、.NET Framework（`csc`），以及 `rc.exe` 或 `windres.exe`。

```powershell
.\build.ps1 -Profile release
```

构建产物输出到 `dist-release\`。

## 运行

运行 `xingqi-launcher.exe`。它需要与 `ruffle_desktop.exe`、`aola-login.exe` 以及 WebView2 相关 DLL 放在同一目录。

## 许可

`upstream/ruffle` 遵循 Ruffle 原项目的许可（MIT / Apache-2.0），详见 `upstream/ruffle/LICENSE.md`。
