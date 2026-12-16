# 星启 · AolaLauncher（奥拉星登录器）

> 本登录器为非官方开源工具，与百田无关，仅供个人学习与兼容性研究，请勿商用或用于作弊。

## 下载与使用（v0.3.0 第三版）

前往 [Releases](https://github.com/LXE-nn/AolaLauncher/releases) 下载最新 **`v0.3.0`** 压缩包（`XingQi-AolaLauncher-v0.3.0-win64.zip`），解压后：

- 双击 **`xingqi-launcher.exe`** 启动登录器（按 `F1` 打开/关闭控制面板）。
- 双击 **`xingqi-workshop.exe`** 启动独立 **改模工坊**（制作/打包本地形象改模资源包）。
- 压缩包内 **`样例改模资源包/`** 目录附带了两套可直接导入体验的改模样例：
  - `xiaozhi.zip`
  - `初音未来.zip`

## v0.3.0 主要更新

- **战斗流畅度与核心引擎深度优化**：
  - 修复 Ruffle 时间轴 `orphan_manager` 的 O(N²) 遍历瓶颈与高频伤害数字同步超分造成的 GPU 管线阻塞，连续出招与多段伤害流畅度大幅提升；
  - 全面收口 AVM2 Hook、按需轮询战斗快照、非阻塞副窗呈现（浏览 F1 控制面板不再卡住游戏主画面）；
  - 重构自适应内存治理器（状态分级、退避与迟滞区间、切场景/退出战斗智能换页与顶部栏一键「释放内存」），移除前台周期性工作集清退卡顿。
- **「大扣血优化」（F1 → 战斗演出）**：
  - 实时跨包合并积压的空回合与状态包，保持队列零积压与内存平稳，收到服务端结算包后秒跳结算，并同步左上角回合数显示。
- **新功能与内置插件增强**：
  - **全活动直达**：收录官方全部活动入口，支持按上架时间区段筛选与收藏置顶；
  - **全地图传送升级**：新增按时间区段筛选与收藏置顶；
  - **暴击统计**：精准解析攻击技能多段命中与暴击次数、自动计算暴击率并展示上回合统计（新增独立「开启统计」开关，关闭时零开销）；
  - **顶部栏「清转圈/提示」**：一键清理卡死转圈加载遮罩与战斗悬浮提示残影。
- **关键问题根治**：
  - 彻底修复 Windows 中文输入法首次输入重复字母 Bug（清理占位符后的越界选区）；
  - 修复旧时代矢量亚比在仓库中不显示改模动态立绘的问题；
  - 修复超宽官方 H5 Spine Boss（如「棋谕万象之冠-真理之后」）因锚点跨零导致的向前偏移与遮罩裁切问题。

## v0.2.0 主要更新

- **全新玻璃卡片控制面板**：按 `F1` 呼出，支持自定义控制面板背景图。
- **自定义战斗背景**：在 `F1 → 战斗演出` 支持选择本地 `PNG`/`JPG` 静态壁纸、`GIF` 动态壁纸或 PNG 序列帧目录，等比铺满替换战斗背景层。
- **内置官方插件扩展**（可在 `F1 → 插件扩展` 独立开关，同时支持外部插件导入）：
  - **形象改模 & 改模工坊**：支持亚比形态、皮肤、海报改模与独立工坊打包，已附带样例改模资源包。
  - **全地图传送**：自动解析奥拉星官方 `config.xml`，收录 2,000+ 历史与现行场景，支持中文名/场景 Key 搜索及隐藏老图筛选一键直达。
  - **阵容预设**：实时读取当前背包 1~6 只亚比与首发顺序，支持自定义名称与备注本地保存，一键从仓库导出恢复阵容。
- **流畅度与体验优化**：
  - 全时代亚比登场/切宠瞬时跳过、统一「屏蔽行动动画」开关；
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
