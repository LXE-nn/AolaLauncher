# 星启 · AolaLauncher（奥拉星登录器）

> 本登录器为非官方开源工具，与百田无关，仅供个人学习与兼容性研究，请勿商用或用于作弊。

## 下载与使用（v0.2.0 第二版）

前往 [Releases](https://github.com/LXE-nn/AolaLauncher/releases) 下载最新 **`v0.2.0`** 压缩包（`XingQi-AolaLauncher-v0.2.0-win64.zip`），解压后：

- 双击 **`xingqi-launcher.exe`** 启动登录器（按 `F1` 打开/关闭控制面板）。
- 双击 **`xingqi-workshop.exe`** 启动独立 **改模工坊**（制作/打包本地形象改模资源包）。
- 压缩包内 **`样例改模资源包/`** 目录附带了两套可直接导入体验的改模样例：
  - `xiaozhi.zip`
  - `初音未来.zip`

## v0.2.0 主要更新

- **全新玻璃卡片控制面板**：按 `F1` 呼出，支持自定义控制面板背景图。
- **自定义战斗背景**：在 `F1 → 战斗演出` 支持选择本地 `PNG`/`JPG` 静态壁纸、`GIF` 动态壁纸或 PNG 序列帧目录，等比铺满替换战斗背景层。
- **内置官方插件扩展**（可在 `F1 → 插件扩展` 独立开关，同时支持外部插件导入）：
  - **形象改模 & 改模工坊**：支持亚比形态、皮肤、海报改模与独立工坊打包，已附带样例改模资源包。
  - **全地图传送**：自动解析奥拉星官方 `config.xml`，收录 2,000+ 历史与现行场景，支持中文名/场景 Key 搜索及隐藏老图筛选一键直达。
  - **阵容预设**：实时读取当前背包 1~6 只亚比与首发顺序，支持自定义名称与备注本地保存，一键从仓库导出恢复阵容。
- **流畅度与体验优化**：
  - 全时代亚比登场/切宠瞬时跳过、统一「屏蔽行动动画」开关、变速扩展至最高 `16.0x`；
  - 内存治理与渲染优化（消除周期卡顿与图鉴图标抖动）；
  - 修复 Windows 中文输入法拼音实时显示与候选框位置对齐。

## 目录结构

| 路径 | 说明 |
|---|---|
| `AolaLauncher/src/` | 启动器（Rust）：获取入口 SWF、拉起播放器、交接登录会话 |
| `AolaLauncher/login/` | 登录窗（C# + WebView2），产物 `aola-login.exe` |
| `AolaLauncher/workshop/` | 独立「改模工坊」（C# + WebView2），产物 `xingqi-workshop.exe` |
| `AolaLauncher/desktop/` | 构建时注入 Ruffle 的补丁、控制面板、插件与战斗演出模块 |
| `AolaLauncher/upstream/ruffle/` | 自维护的 Ruffle 分支，基线提交见 `ruffle-revision.txt` |
| `AolaLauncher/packaging/` | 单文件 exe 打包脚本 |
| `AolaLauncher/assets/` | 图标与资源 |

## 从源码构建

需要 Rust 工具链、.NET Framework（`csc`），以及 `rc.exe` 或 `windres.exe`。

```powershell
cd AolaLauncher
.\build.ps1 -BuildProfile release
```

产物输出到 `AolaLauncher/dist-release`（包含 `xingqi-launcher.exe`、`ruffle_desktop.exe`、`xingqi-workshop.exe`、`aola-login.exe` 与 WebView2 依赖）。

## 许可

本仓库以 **MPL-2.0** 发布，全文见 [`LICENSE`](LICENSE)。

`AolaLauncher/upstream/ruffle/` 是 Ruffle 的修改版分支，遵循原项目的 MIT / Apache-2.0 双许可，许可文本见 [`AolaLauncher/upstream/ruffle/LICENSE.md`](AolaLauncher/upstream/ruffle/LICENSE.md)。本仓库对该分支的字形与高清资源替换、窗口缩放、显示缓存、Spine 渲染、IME 对齐、自定义战斗背景与开发者面板等处做了修改。
