<div align="center">

# Hexrs

**面向《英雄联盟》海克斯大乱斗（ARAM Mayhem / KIWI）与斗魂竞技场（Arena）的极轻量级桌面辅助工具**

基于 **Rust + GPUI** 原生 GPU 加速架构打造 · 零遮挡选人决策 · 加载 10 人战力总览 · 局内长按 `Tab` 战绩面板 · 3/4 卡海克斯实时 OCR 评分

<p>
  <a href="https://github.com/zoffyultraman/Hexrs/releases"><img src="https://img.shields.io/github/v/release/zoffyultraman/Hexrs?label=Release&color=F0C46C&style=flat-square" alt="Latest Release" /></a>
  <a href="https://github.com/zoffyultraman/Hexrs/actions/workflows/build.yml"><img src="https://img.shields.io/github/actions/workflow/status/zoffyultraman/Hexrs/build.yml?branch=main&label=Windows%20x86_64&style=flat-square" alt="Build Status" /></a>
  <img src="https://img.shields.io/badge/Platform-Windows%20x86__64-0078D6?style=flat-square" alt="Platform Windows x86_64" />
  <img src="https://img.shields.io/badge/Rust%20%2B%20GPUI-0.2.2-DEA584?style=flat-square" alt="Rust + GPUI" />
  <a href="./LICENSE"><img src="https://img.shields.io/badge/Code%20License-GPL--3.0-blue?style=flat-square" alt="Code License GPL-3.0" /></a>
  <a href="./licenses/CC-BY-NC-4.0-LICENSE"><img src="https://img.shields.io/badge/Data%20License-CC%20BY--NC%204.0-2DD4BF?style=flat-square" alt="Data License CC BY-NC 4.0" /></a>
</p>

<p>
  <a href="#实机预览">实机预览</a> ·
  <a href="#核心特性">核心特性</a> ·
  <a href="#v2-海克斯大乱斗战力评分与开黑识别">V2 战力评分</a> ·
  <a href="#下载与快速上手">下载与使用</a> ·
  <a href="#自定义称号梯度">自定义配置</a> ·
  <a href="#项目架构">项目架构</a> ·
  <a href="#开源协议与数据声明-license--data-attribution">开源协议</a>
</p>

<br />

<img src="./docs/images/champ-select-lobby.jpg" alt="Hexrs 选人阶段完整实机预览（左侧吸附侧边栏 + 顶部备选栏贴底铭牌 + 队友 V2 战力渐变 HUD）" width="100%" />

<sub>选人界面实机效果：左侧停靠侧边栏 · 顶部 0px 贴底备选铭牌（含 S+ 鎏金高光底线）· 原生渐变三行队友微 HUD（已对召唤师 ID 与聊天打码）</sub>

</div>

---

## 实机预览

<table>
  <tr>
    <td width="50%" align="center">
      <img src="./docs/images/champ-select-cards.jpg" alt="海克斯大乱斗三卡选英雄界面评分条" width="100%" />
      <br />
      <sub><strong>选人三卡实时评分（含天选居中卡）</strong>：在 2/3 卡正下方零遮挡展示评级、英雄名与胜率，同时预览全队 V2 战力分与连胜/连败状态</sub>
    </td>
    <td width="50%" align="center">
      <img src="./docs/images/in-game-augments.jpg" alt="局内三卡海克斯实时 OCR 评分条" width="100%" />
      <br />
      <sub><strong>局内海克斯 3/4 卡实时 OCR 评分</strong>：按需抓屏自动对齐每张海克斯卡牌正上方，展示英雄搭配梯度、胜率、选取率、最优 <strong>★ 推荐</strong> 与低样本刷新提醒</sub>
    </td>
  </tr>
  <tr>
    <td width="50%" align="center">
      <img src="./docs/images/loading-screen-overview.jpg" alt="加载界面 10 人综合战力总览与顶部 VS 概览栏" width="100%" />
      <br />
      <sub><strong>10 人加载总览</strong>：全分辨率按比例贴合 10 张英雄加载卡顶部，展示梯度、胜率、V2 战力分、开黑与 <strong>★ MVP</strong>，顶部 VS 栏实时汇总双方均分与车队结构</sub>
    </td>
    <td width="50%" align="center">
      <img src="./docs/images/in-game-tab-scoreboard.jpg" alt="局内长按 Tab 双侧 10 人实时战绩面板与右上角可折叠出装 HUD" width="100%" />
      <br />
      <sub><strong>局内长按 <code>Tab</code> 双侧战绩</strong>：按住 <code>Tab</code> 在原生战绩框两侧逐行对齐展示 10 人实时强度与评分（松手即隐、零点击遮挡），右上角同步提供可折叠六神装 HUD</sub>
    </td>
  </tr>
</table>

---

## 核心特性

Hexrs 围绕 **“不干扰操作、平时零开销、信息一眼即懂”** 三个目标设计，完整覆盖 **选人决策 → 加载 10 人总览 → 局内实战（出装 / 海克斯 / Tab 战绩）** 全流程：

### 1. 选人阶段（Champ Select）· 四窗协同，绝不遮挡客户端交互

所有客户端叠层均采用**局部极窄独立窗口** + Windows 11 DWM 无边框净化（`DWMWA_COLOR_NONE`），严格避开头像、换英雄与卡牌点击区域：

| 悬浮模块 | 位置 | 核心能力 |
| :--- | :--- | :--- |
| **左侧吸附侧边栏** | 客户端左侧边缘（`320px`） | 全队英雄与备选池（Top 12）胜率排行（含 `增`/`削`/`调` 平衡微标）、**当前英雄及预览抽屉 ARAM 英雄平衡 Buff 展示**（伤害/承伤/急速/治疗/护盾/韧性等增减益，斗魂竞技场自动隐藏）、Top 5 搭档推荐与阵容短板诊断（缺法伤/前排/硬控）、自动展开当前英雄核心海克斯 Top 3 与**推荐六神装**、**游戏内商店出装方案自动/一键同步**（无损保留自建装备页）、开黑车队摘要卡片；顶栏内置版本号与**应用内一键热更新进度角标**，并在缺少系统中文 OCR 或检测到独占全屏时展示紧凑告警条 |
| **海克斯渐变队友微 HUD** | 左侧 5 名队友卡右侧（`110~125px`） | GPUI 原生平滑线性渐变暗底 + 最右侧 `3px` 梯队色条；第 1 行去框展示梯度徽章与 `Consolas` 加粗胜率；第 2 行以极简玩家剪影图标区分 V2 战力分与称号；第 3 行以 `16px` 幽灵微胶囊并排显示开黑（`● 黑1`）、上局 **`★ MVP`** 与 `N连胜`/`N连败` |
| **备选池无缝铭牌底座** | 顶部 10 格备选池头像正下方 | `16~18px` 瘦身铭牌 `0px` 无缝紧贴头像底边、**零像素覆盖头像点击区**；顶部直角 + 底部 `2px` 微圆角 + `2px` 梯队色底线（`S+`/`S` 高光描边），余光一扫即锁定强力英雄 |
| **中央选卡徽章条** | 2 张 / 3 张选英雄卡正下方 | 通过 LCU `subset-champion-list` 实时读取海克斯大乱斗 2 卡或 3 卡（自动适配第 3 张天选卡居中排列），在卡牌下方空白区渲染评级、英雄名与胜率，**零像素覆盖卡牌**，选定后立即隐藏 |

### 2. 加载界面（Loading Screen）· 10 人战力总览与自动排卡对齐

* **全分辨率比例对齐**：全窗口点击穿透贴合 `League of Legends.exe`（自适应 1080p / 2K / 4K），在双方 10 张英雄加载卡顶部展示英雄梯度、胜率、V2 综合评分与开黑 / `★ MVP` / 连胜连败标签；顶部中央 VS 概览栏汇总双方均分、开黑结构与连胜人数。
* **OCR 自动校准卡序与精准控显**：通过 WinRT OCR 识别加载界面各列英雄与召唤师名，自动校准从左到右的真实卡片顺序；结合 Live API 对局计时推进与 `GameStart` 事件精准控制隐藏时机，避免加载尚未完成时提前消失。

### 3. 局内阶段（In-Game）· 可折叠出装 HUD + 海克斯选卡条 + 长按 `Tab` 双侧战绩

* **左上角可折叠出装 HUD（展开 `324×334`，含水晶倒计时时自动扩展至 `324×362` / 收起 `324×46`）**：默认停靠左上角（托盘可一键切右上角），标题栏支持一键**「收起 / 展开」**；融合 `Live Client Data API (127.0.0.1:2999)`、原始英雄名与 LCU 局内名单精准锁定当前英雄（兼容对局中途启动 Hexrs）：
  * **泉水买装经济提醒 + 水晶复活倒计时**：实时读取当前金币、死亡复活倒计时与身上散件价格，提示「泉水可买 / 含散件可合大件 / 差额 ≤ 400g / 满神装买合剂」并在可购装备格左上角高亮 **`可买`** 角标；水晶被推后自动追踪 300s 倒计时（附 15s 即将复活校准），收起态亦优先提醒紧迫倒计时或可买状态。
  * **6 件常规出装 + 3 格独立局势动态推荐**：上方 2×3 固定展示常规 6 件推荐出装并实时高亮已购装备，下方独立提供 3 格**「局势动态推荐」**区（开局无触发时保持空格子，根据敌方真实已购装备、KDA 与 `ChampionKill` 击杀来源动态推荐最多 3 件对策装，涵盖 `重伤` / `破盾` / `破甲` / `法穿` / `打坦` / `抗AP` / `抗AD` / `抗暴击` / `防刺客` / 防御鞋，严格去重并遵守唯一被动互斥规则）。
* **长按 `Tab` 左右双侧 10 人战绩面板**：采用无全局钩子状态轮询（自动忽略 `Alt+Tab` / `Ctrl+Tab` / `Win+Tab`），长按 `Tab` 即在原生战绩框左右外侧逐行对齐展示双方 10 人英雄强度与 V2 战力评分，松手即隐、完全点击穿透不挡操作；融合 Live API 与 LCU 评分完整兼容**主播模式 / 匿名对手**，并借助 2× 放大 OCR 自动校准行序。
* **按需 WGC + WinRT 原生 OCR 动态 3/4 卡海克斯评分条**：
  * 结合 ARAM 等级节点（`3 / 7 / 11 / 15 / 21` 级）与开局 / 阵亡 / 泉水状态门控按需抓屏，平时完全休眠零帧率损耗；
  * 自动兼容常规 **3 张海克斯卡** 与特殊乐队机制（如“音乐大师 烬”出现的 **4 张海克斯卡**），支持单字/双字/折行标题识别与单卡漏字插值补位；
  * 在每张海克斯卡牌正上方动态对齐渲染高对比度紧凑卡片（`46 DIP`），展示**英雄搭配梯度、平滑胜率、选取率**并以金框 + 金色 **`★ 推荐`** 角标高亮最优选项；当该英雄对该海克斯样本量过低（`< 30` 场或无统计）时提示 **`⚠ 数据过少 · 建议刷新`**。
* **前台焦点门控**：切屏离开游戏或客户端至桌面、浏览器等其他软件时，自动隐藏叠加层，绝不遮挡日常桌面窗口。

### 4. 极简便携、客户端效率工具与本地个人海克斯复盘

* **拟人随机自动接受对局 + 商店出装方案同步**：通过官方 LCU 接口支持匹配弹出后**随机延迟 `2~5 秒`（精确到毫秒、基于系统熵源且连续不重复）**自动接受对局，等待后二次校验状态与开关状态（手动接受/拒绝或取消匹配时自动跳过）；选人锁定后自动写入 `[Hexrs]` 商店装备方案（无损保留用户原有全部自定义装备页），两项开关均可在托盘/面板随时切换并持久化到 `data/settings.json`。
* **本地个人海克斯复盘与战绩统计**：每局结算自动将本人零 PII 战绩（英雄、胜负、KDA、出装与已选海克斯符文）写入独立的 `data/personal_history.db`（与 `meta.db` 物理隔离，数据热更新与主程序热更新均不会覆盖）。托盘一键打开**「海克斯复盘与战绩」**面板，支持按模式筛选查看总场次/胜率/KDA/连胜连败、个人海克斯胜率榜、常用英雄战绩与近期对局复盘。
* **绿色便携目录**：无需安装运行库，运行时数据（`meta.db`、`personal_history.db`、`settings.json`、图标缓存、`rating_titles.json`、`hexrs.log`）默认保存在 `Hexrs.exe` 同级 `data/` 目录（若目录只读则自动回退至 `%LOCALAPPDATA%\Hexrs`）。
* **数据热更新 + 客户端应用内一键热更新双通道**：
  * **数据热更新**：后台基于 `manifest.json` + SHA-256 校验 + `Zstd` 压缩包原子热更新 `meta.db`（含全英雄 ARAM 平衡修正表）；
  * **客户端一键热更新**：内置版本号展示与 **GitHub Releases 自动检测**（正式版仅追踪正式版通道），发现新版后可在托盘菜单、选人侧边栏或诊断面板一键下载 ~4.6 MB 的 `Hexrs.exe.zst`，流式展示实时进度条，依次完成**目录写权限预检 → `SHA256SUMS.txt` 双重校验 → Windows PE 文件头校验 → 无脚本 NTFS 原地原子替换 → 无缝重启（沿用管理员权限）并自动清理 `.old` 残留**；完整保留个人战绩与设置，同时保留「网页下载 ↗」兜底入口。
* **独占全屏预警 + Windows 中文 OCR 自检与诊断面板**：
  * 启动及进选人时只读检测 LCU 游戏设置与 `game.cfg` 的 `WindowMode`，若为独占全屏（`0`）立即在托盘、选人侧边栏和诊断面板告警，并附「打开配置目录」「重新检测显示模式」按钮；
  * 后台独立线程检测系统 `Windows.Media.Ocr` 中文语言包，缺失时提供 **「打开语言设置」「复制安装命令」「重新检测 OCR」** 一键修复按钮；诊断面板同时支持无需对局即可体验的 5 种 UI 快速预览模式。

---

## V2 海克斯大乱斗战力评分与开黑识别

### 1. SGP + LCU 双通道纯模式采集

* **主通道（SGP）**：自动识别国服全部腾讯大区与外服节点，使用客户端本地 `/entitlements/v1/token` 令牌携带 **`tag=q_2400`** 一次请求拉满最近 **20 场纯海克斯大乱斗** 对局（不掺杂排位/匹配/云顶），且单次响应自带全员 10 人数据。
* **兜底通道（LCU）**：当 SGP 节点或令牌暂不可用时自动无缝降级到本地 LCU 接口拉取并在客户端按 `queueId == 2400 || gameMode == "KIWI"` 过滤。
* **样本与隐私规则**：自动剔除 `< 300s` 重开/秒投局；有效样本 `< 3` 场显示 `样本少`；国服私密生涯（401/403）及局内主播模式匿名对手统一显示灰色 **`隐藏`** 徽章。

### 2. V2 五维 100 分自适应评分模型

针对海克斯大乱斗节奏与符文改变英雄定位的特性，引入**贝叶斯平滑胜率**与**自适应 Top-2 定位贡献池**，消除纯 C 位、开团坦克与软辅之间的职业歧视：

| 维度 | 满分 | 计算逻辑（SGP 全队基准 / LCU 分均兜底） |
| :--- | :---: | :--- |
| **平滑胜率** | `25` | 贝叶斯平滑 $WR' = \frac{W + 2}{N + 4}$，映射区间 `0.25 ~ 0.75`（防极小样本刷满分） |
| **自适应 Top-2 定位池** | `35` | 逐局计算 **输出** / **有效坦度**（`totalDamageTaken + damageSelfMitigated`） / **功能**（`max(队友治盾, 控制时长 timeCCingOthers)`）归一化分，取最高两项按 `0.70 × S1 + 0.30 × S2` 加权后求均值 |
| **参团率** | `15` | 逐局 `(K + A) / 队总击杀` 映射 `0.38 ~ 0.85` 取均值 |
| **全局修正 KDA** | `15` | 先对近 20 场全局累加 `Σ(K + A) / max(ΣD, 1)` 再映射 `1.0 ~ 4.5`（杜绝单局 0 死拉爆均值） |
| **经济贡献** | `10` | 逐局 `个人经济 / 队均经济` 映射 `0.82 ~ 1.18` 取均值 |

### 3. 并查集开黑识别、各车队上局 MVP 与连胜/连败

* **开黑车队识别**：基于 `TeamUpGraph` + `UnionFind` 分析近 20 场海克斯大乱斗同队历史，两两同队 **`≥ 2` 场** 归组标记为 `● 黑1` / `● 黑2`（支持穿透隐藏战绩——只要车队内有一名成员公开战绩即可关联识别）。
* **车队独立“上局 MVP”**：对每个独立开黑小组（例如 `2 + 3` 对局中的 2 人组与 3 人组），各自提取该组最近一场共同同队对局，按 V2 单局 75 分表现模型评出每组最高分成员并授予金色 **`★ MVP`** 幽灵胶囊。
* **连胜 / 连败标签**：从最新一场纯海克斯大乱斗向前连续统计，达到 `≥ 3` 胜/负即展示 **`N连胜`** / **`N连败`** 短签。

---

## 下载与快速上手

> **运行环境要求**：
> * **系统架构**：仅支持 **Windows 10 / 11 x86_64（64 位）**，暂不支持 ARM64 或 32 位系统。
> * **游戏显示模式**：局内请设为**无边框窗口化**（确保海克斯选卡评分条与 `Tab` 战绩面板正常置顶且不挡点击）。
> * **中文 OCR 组件**：局内海克斯选牌、加载排卡和 `Tab` 行序校准依赖系统自带的 **Windows 简体中文 OCR 组件**（标准简体中文 Windows 默认自带；精简版 / LTSC / 英文系统若缺失，客户端会在托盘与诊断面板主动提示修复方法）。

1. **首次安装**：前往仓库 [Releases](https://github.com/zoffyultraman/Hexrs/releases) 页面下载最新正式版压缩包（如 `Hexrs-v0.0.6-windows-x86_64.zip`）；后续版本可直接在托盘菜单、选人侧边栏或诊断面板点击**一键热更新**自动下载 `Hexrs.exe.zst`、校验 `SHA256SUMS.txt` 并原地替换重启。
2. 解压后得到自带完整根目录的便携文件夹 `Hexrs/`：
   ```text
   Hexrs/
   ├── Hexrs.exe                 # 主程序（Windows x86_64，支持应用内一键热更新）
   ├── LICENSE                   # 本项目源代码协议 (GNU GPL-3.0)
   └── data/
       ├── LICENSE               # 第三方数据协议 (CC BY-NC 4.0)
       ├── meta.db               # 预置海克斯大乱斗英雄/符文/六神装与 ARAM 平衡数据库
       ├── version.txt           # 本地数据库版本号
       ├── rating_titles.json    # 自定义召唤师称号梯度配置（支持热加载）
       ├── personal_history.db   # 首次对局结算后自动创建（本地零 PII 个人复盘库，热更新保留）
       └── settings.json         # 自动接受对局/商店同步等偏好设置（热更新保留）
   ```
3. 双击 `Hexrs/Hexrs.exe` 启动，程序常驻系统托盘；打开《英雄联盟》客户端进入选人、加载或对局后将自动切换工作模式，局内长按 `Tab` 键即可查看双方 10 人实时战绩评分。

### 自定义称号梯度

首次运行会在 `Hexrs/data/rating_titles.json` 自动生成默认配置（右键系统托盘 → **打开数据目录** 即可编辑）。修改分数阈值或文案保存后，**下次进入选人界面自动热加载，无需重启程序**：

```json
{
  "tiers": [
    { "min_score": 82, "label": "夯" },
    { "min_score": 70, "label": "顶级" },
    { "min_score": 58, "label": "人上人" },
    { "min_score": 45, "label": "NPC" },
    { "min_score": 0,  "label": "拉完了" }
  ],
  "insufficient_samples": "样本少",
  "private_profile": "隐藏"
}
```

<details>
<summary><strong>常见问题排查、环境变量与源码构建说明（点击展开）</strong></summary>

#### 1. 常见问题排查
* **海克斯选牌不显示梯度/胜率（或客户端提示缺少 Windows 中文 OCR）**：
  * 原因：精简版 / LTSC / 英文版 Windows 可能未安装简体中文 `Windows.Media.Ocr` 可选功能组件，导致海克斯选牌、加载排卡与 `Tab` 行序 OCR 无法启动。
  * 修复：在托盘右键打开 **显示诊断面板**，可直接点击 **「打开语言设置」** 补装简体中文语言功能，或点击 **「复制安装命令」** 后在**管理员 PowerShell** 中运行：
    ```powershell
    Add-WindowsCapability -Online -Name "Language.OCR~~~zh-CN~0.0.1.0"
    ```
  * 验证已安装 OCR 语言列表（确认包含 `zh-Hans-CN` 后重启 Hexrs 或点击诊断面板 **「重新检测 OCR」**）：
    ```powershell
    [Windows.Media.Ocr.OcrEngine, Windows.Foundation, ContentType=WindowsRuntime]::AvailableRecognizerLanguages | Select-Object LanguageTag, DisplayName
    ```
* **局内悬浮窗被游戏遮挡**：请将游戏内视频显示模式设为**无边框窗口化**（独占全屏会阻止系统级置顶悬浮窗绘制）。
* **局内 `Tab` 战绩面板轻微偏移**：请确认游戏内设置的 **界面缩放（HUD Scale）** 保持默认 `100%`（所有定位均按游戏窗口宽高比例自适应 1080p / 2K / 4K）。
* **国服 / WeGame 下无法识别选人界面**：若客户端以管理员权限启动，请右键托盘选择**“以管理员身份重启 (UAC)”**（或打开诊断面板点击提权按钮）。
* **应用内一键热更新提示无写入权限或下载超时**：若将程序解压在 `Program Files` 等系统受保护目录，请先右键托盘选择**“以管理员身份重启 (UAC)”**后再更新；若直连 GitHub 较慢，可配置 `HEXRS_UPDATE_MIRROR_PREFIX` 环境变量使用 `https://` 加速代理，或直接点击诊断面板底部 **「网页下载 ↗」** 手动覆盖 `Hexrs.exe`。
* **Windows Defender / 安全软件误报**：开源便携 `.exe` 暂未配置商业代码签名证书；所有发布产物均由本仓库 GitHub Actions 公开源码自动编译，核对发布记录与 `SHA256SUMS.txt` 后可手动加入信任白名单。

#### 2. 可选环境变量
* `HEXRS_MANIFEST_URL`：自定义数据热更新 `manifest.json` 地址（默认指向本仓库 `data` 分支）。
* `HEXRS_RELEASES_API_URL`：自定义客户端版本更新检查的 GitHub Releases API 地址。
* `HEXRS_UPDATE_MIRROR_PREFIX`：可选配置 `https://` 加速前缀（例如 `https://gh-proxy.com/`），用于加速应用内一键热更新拉取 `Hexrs.exe.zst` 与 `SHA256SUMS.txt`。
* `HEXRS_TELEMETRY_URL`：配置匿名战绩众包上报接收端 URL（默认未配置，自动跳过网络上报）。

#### 3. 从源码构建（Windows x86_64）
需要 Rust Stable (`x86_64-pc-windows-msvc`)、MSVC Build Tools、Windows SDK（含 `fxc.exe`）及 Python 3.12：
```powershell
python -m pip install -r scripts/requirements.txt
python scripts/fetch_cdragon.py --output dist/cdragon_meta.json
python scripts/calc_meta.py --input dist/cdragon_meta.json --out-dir crates/hex-data/assets
cargo build --release --target x86_64-pc-windows-msvc --bin Hexrs
```

</details>

---

## 项目架构

```mermaid
flowchart LR
    Core["hex-core
LCU WS/REST · SGP q_2400 · Live API 2999
V2 评分与开黑 · 2~5s随机自动接受 · 商店同步 · 全屏检测"]
    Vision["hex-vision
按需 WGC 抓屏 · ARAM 门控 · OCR 环境自检
3/4卡海克斯 · 加载排卡 · Tab 2x放大对齐"]
    Data["hex-data
内存 SQLite · ARAM 平衡表 · 个人复盘库
局势出装/经济 · Zstd 热更新 · 应用内一键自更新"]
    UI["hex-ui (GPUI 0.2.2)
选人侧边栏与窄条 · 加载10人条 · Tab双侧面板
可折叠出装 HUD · 个人复盘 · 诊断与热更新进度"]

    Core --> UI
    Vision --> UI
    Data --> UI
    Data --> Vision
```

```text
Hexrs/
├── crates/
│   ├── hex-core/        # 进程监控、LCU/SGP 双通道、Live API (2999)、10 人加载与局内名单、V2 评分与开黑、随机自动接受与商店出装同步
│   ├── hex-vision/      # WGC 按需抓屏、WinRT OCR（海克斯/加载排卡/Tab 2x 放大对齐与环境自检）、DCT-II pHash
│   ├── hex-data/        # 内存只读 SQLite 引擎、ARAM 平衡表、局势动态出装与经济提醒、个人复盘库、Zstd 热更新与应用内原子自更新
│   └── hex-ui/          # GPUI 选人侧边栏与窄条、加载 10 人总览、长按 Tab 双侧面板、可折叠出装 HUD、海克斯评分条、个人复盘与托盘诊断
├── scripts/
│   ├── fetch_cdragon.py # 拉取 CommunityDragon 英雄/装备/海克斯元数据、pHash 与全英雄 ARAM 平衡修正
│   └── calc_meta.py     # 融合 czgreat/aramhex-data 与 ARAM 平衡表生成平滑胜率、六神装、meta.db.zst 与 manifest.json
├── docs/images/         # README 选人与局内实机展示截图
├── licenses/
│   └── CC-BY-NC-4.0-LICENSE
└── .github/workflows/   # Windows 自动构建、便携双协议 Release 打包（含 Hexrs.exe.zst + SHA256SUMS.txt）与数据定时更新
```

---

## 合规与隐私承诺

* **零侵入安全红线**：绝不读取游戏内存、绝不注入 DLL、绝不修改封包、绝不使用 `SetWindowsHookEx` 全局钩子、局内绝无任何自动点击或代操作行为（大厅阶段仅提供基于官方 LCU 接口的可选「自动接受对局」与「商店出装同步」开关）。
* **仅限官方与系统标准接口**：所有能力严格限定在官方本地接口（LCU / SGP / Live Client Data API）、`Windows.Graphics.Capture` 与系统原生 `Windows.Media.Ocr` 范围内。
* **最小化本地隐私处理**：选人、加载与 `Tab` 阶段查询的队友/对手 PUUID、战绩及 OCR 识别文本仅在**本地内存中瞬时匹配与短暂缓存**，绝不写入 `hexrs.log`、绝不落盘、绝不上传至任何服务器；可选的匿名 EOG 统计在反序列化阶段即彻底剥离所有召唤师名称、Riot ID、PUUID 与对局 ID。

---

## 致谢与参考

* [czgreat/aramhex-data](https://github.com/czgreat/aramhex-data)：提供高质量的海克斯大乱斗英雄、海克斯符文与出装统计数据。
* [LeagueAkari](https://github.com/LeagueAkari/LeagueAkari)（MIT License）：本项目的 SGP `tag=q_2400` 队列查询策略、团队贡献比评分思想及图/并查集开黑推理方案均参考自其优秀的开源设计。
* [CommunityDragon](https://communitydragon.org/)：提供基础英雄、装备与海克斯图标及静态元数据。
* [nomi-san/balance-buff-viewer](https://github.com/nomi-san/balance-buff-viewer)（MIT License）：提供持续随游戏版本同步的 ARAM 英雄平衡 Buff 修正数据。

---

## 开源协议与数据声明 (License & Data Attribution)

本项目采用**代码与数据分离**的许可方式：

### 1. 源代码协议
本仓库中的所有原创源代码均基于 **[GNU General Public License v3.0 (GPL-3.0)](./LICENSE)** 协议开源。你可以自由地使用、修改和分发这些代码。

### 2. 第三方数据协议
本项目运行所依赖的《英雄联盟》海克斯大乱斗相关统计数据来源于开源仓库 [czgreat/aramhex-data](https://github.com/czgreat/aramhex-data)（已获作者在 [Issue #4](https://github.com/czgreat/aramhex-data/issues/4) 中明确授权使用）。

* **数据许可协议**：该部分数据独立遵循 **[CC BY-NC 4.0（署名-非商业性使用 4.0 国际许可协议）](https://creativecommons.org/licenses/by-nc/4.0/deed.zh-hans)**（协议原文：[本地副本](./licenses/CC-BY-NC-4.0-LICENSE) / [上游原文](https://github.com/czgreat/aramhex-data/blob/main/LICENSE)），**不受本项目的 GPL-3.0 协议管辖**。
* **修改说明**：本项目对原数据进行了筛选与结构重组（结合贝叶斯平滑与 CommunityDragon / Data Dragon 基础元数据，构建本地只读 SQLite 索引与六神装推荐方案）。
* **商业使用提示**：Hexrs 本身完全免费且无商业用途。如果你计划基于 GPL-3.0 协议对本项目进行商业化分发或二次开发，**必须先移除 `aramhex-data` 相关数据并替换为自有数据源**，以免违反 CC BY-NC 4.0 的非商业性条款。
