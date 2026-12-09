# hp1200-turbo-rs

> **HP DeskJet 1200 Series V4 打印机驱动逆向剖析与 Rust SIMD 极速重构**  
> *Reverse-Engineering & Zero-Dependency Rust SIMD Optimization of the Legacy HP DeskJet 1200 PCL-3 Printer Driver*

[![Language: Rust](https://img.shields.io/badge/Rust-2021-orange.svg)](https://www.rust-lang.org/)
[![Dependencies: Zero](https://img.shields.io/badge/External%20Crates-0-brightgreen.svg)](#)
[![SIMD: AVX2 / SSE2](https://img.shields.io/badge/SIMD-AVX2%20%2F%20SSE2-blue.svg)](#)
[![Platform: Windows x64](https://img.shields.io/badge/Platform-Windows%20x64-0078D6.svg)](#)
[![License: MIT](https://img.shields.io/badge/License-MIT-yellow.svg)](LICENSE)

**`hp1200-turbo-rs`** 对 Windows 现役 **HP DeskJet 1200 series PCL-3**（V4 XPS 驱动包 `hpygid31_v4`，版本 `31.01.2001.9295`）的原生 PE64 二进制、GPD 配置与 USB 双向脚本进行了系统级反汇编分析，定位出 7 项隐藏在生产版本中的严重性能瓶颈，并使用 **零外部依赖纯 Rust + 运行时 AVX2/SSE2 SIMD** 重构了其核心热路径。

> **里程碑（2026-12-09）**：独立纯 Rust OCM（`hp1200-ocm` / `hpygiddrv31_rs.dll`）已**完整实现并通过真实 V4 打印管线全矩阵验证**——以管理员身份覆盖安装进现役驱动包后，**普通 Windows 应用打印**（经 `HP DeskJet 1200 series` 队列）即走 Rust SIMD 编码内核，不再依赖原版 `/Od` OCM。**300/600/1200 DPI × 彩色/灰度/黑白 × A4/Letter/Legal/A5 全部 exit 0、处理器 `0x0`、声明 DPI 与纸张命令正确、无 824 致命错误**（见 [全矩阵验证](#全-dpi--彩色黑白--纸张矩阵验证2026-12-09最终生产-dll)）。关键根因修复：id=5 通用单 contone 描述符（旧双平面仅 600dpi 彩色有效）+ 真实 DPI 捕获 + 动态纸张尺寸。详见 [完整 OCM 替换](#完整-ocm-替换三处关键-abi-修复) 与 [REPORT.md](REPORT.md)。

---

## 核心逆向发现：为什么古老驱动跑得这么慢？

通过对驱动包核心组件 `hpygiddrv31.dll`、`hpbxpsv431.dll`、`hpfime53.dll` 及 `hpgid31v4-bidiUSB-CCB.js` 的 PE64 `.pdata` 函数表、MSVC RTTI 虚表及机器码画像（工具见 [`analysis/`](analysis/)），我们发现了 7 个令人意外的生产级瓶颈：

| # | 原始组件与定位 (RVA) | 反汇编实证瓶颈 |
| :-: | :--- | :--- |
| **1** | `hpygiddrv31.dll` (1.26 MB) | **生产 DLL 竟然以 MSVC `/Od`（零优化）编译！** 前 15 大函数中 11 个呈典型 `/Od` 栈溢出代码生成（`[rsp+]` 访存比达 `0.41`，单函数多达 `71` 次 `imul rax, 0/1`），驱动核心 **0 条 SIMD 指令**。 |
| **2** | `CM10::ProcessRow` (`0x12d60`) & `CM10::Compress` (`0x12180`) | 每条 RGB 扫描线均执行 `malloc` + `memset(0xFF)` + 2×`memcpy_s` + `free`（A4 600 DPI 单页 14,032 次堆分配）及运行时大小端探测；跳过空白像素时每像素做 2 次非内联 `GetPixel` 调用（约 65 指令/像素）；字面量循环内每像素做硬件除法 `idiv 255`。 |
| **3** | `CM9::ProcessRow` (`0x14190`) & `CM9::Compress` (`0x13660`) | 每条 1-bit K 扫描线执行 `malloc` + **2×`memset(0)` + 3×`memcpy`** + `free` + 第 4 遍标量全零扫描；且 `0x1800138fd` 存在种子行命中后仍无条件回退 1 字节的压缩效率缺陷。 |
| **4** | ERNIE 4×4 预平滑 (`0x162c0` 等 5× 7,707B 克隆函数) | `/Od` 导致每个 4×4 像素块触发 **25+ 次非内联函数调用**（`GetR/G/B`、`IsWhite`、`IsSimilar` 含 3 次 `crt!abs`、16×`SetPixel`），A4 600 DPI 单页产生超 **5,400 万次函数调用**。 |
| **5** | `hpbxpsv431.dll` `ImxCpuCapsGet` (`0x3bee0`) | 完整机器码仅 3 字节：`xor eax, eax; ret`（**硬编码返回 `0`**），直接禁用现代 CPU SIMD；前 15 大渲染函数（138,272 指令）**0 条 AVX 指令**。 |
| **6** | `hpfime53.dll` (2017 年编译, Matterhorn A.07) | 最大热点函数 `0x64025de1`（13,882B，3,395 指令）在栈上溢出 60+ 邻域行偏移，纯标量且无空白跳过。 |
| **7** | 遥测/FDU 阻塞 & `hpgid31v4-bidiUSB-CCB.js` | 生产打印路径含 `OutputDebugStringW` 刷屏、1.2 KB 冗余 `JobAcct` PJL、同步阻塞写遥测库线程（`0x449e0`）与固件更新器；USB Bidi 脚本的 `sleep()` 为 **100% CPU 忙等死循环**（每 50 次读块自旋 1 秒）且存在 $O(N^2)$ 字符串拼接与 `len != NaN` 漏洞。 |

详细反汇编地址、协议位域解析与实验记录见完整报告 [**REPORT.md**](REPORT.md)。

---

## 实际生效范围（必读）

在 Windows V4 打印筛选器宿主 `printfilterpipelinesvc.exe` 中进行的实机模块轮询、PE64 深度逆向与**真实打印管线 trace** 证实：

| 使用路径 | 实际运行的组件 | Rust SIMD 提速 | 说明 |
| :--- | :--- | :---: | :--- |
| **完整 OCM 覆盖安装后·普通 Windows 应用打印** | 纯 Rust `hpygiddrv31.dll`（`hp1200-ocm`）+ 原版 `hpbxpsv431.dll` XPS RIP | **已生效（2026-12-09 实证）** | 以管理员运行 `scripts\install_complete_ocm_overwrite.ps1` 覆盖现役包后，经 `HP DeskJet 1200 series` 队列的普通打印即走 Rust SIMD 编码（`SendBand` 路径）。文件试印 1,071,834 B 合法 PCL3GUI，处理器返回 `0x0`。 |
| **`hp1200_opt.exe` 编码 / RAW 直打** (`encode-ppm` / `spool`) | 纯 Rust `hp1200-core` + `winspool.drv` RAW | **已生效（开箱即用）** | 绕过整个 V4 管线，无需管理员权限、无需测试签名、不修改 DriverStore。零风险提速通道。 |
| **原生 C ABI 集成** (`hp1200_driver_rs.dll`) | Rust `Hp1200*` / `ImxCpuCapsGet` / Matterhorn | **已生效** | 供第三方工具直接调用高速 CM9/CM10/ERNIE/PCL3GUI 编码内核。 |
| **独立并存 V4 签名包** (`hp1200_turbo_v4`) | 纯 Rust OCM + 优化 GPD/Bidi | 需 WDK 签名后安装 | 不修改原厂 DriverStore 的官方 `pnputil` 路径；需 WDK `Inf2Cat` + 受信任代码签名证书生成 `.cat`（本机尚未完成）。 |
| **`hpfime53.dll` / `hpfime53_rs.dll`** (`*EasyColorLibraryName`) | **未被宿主加载（惰性）** | 未生效 | HP 已在 INF/PipelineConfig 中移除 `EasyColorPrefilter`，GPD 中的 `*EasyColorLibraryName` 在当前 V4 管线中不触发加载。 |

> **覆盖安装 vs 并存签名包**：覆盖安装直接替换现役 DriverStore 包内的 `hpygiddrv31.dll`，**无需 WDK/证书/testsigning**（修改的是已安装文件，绕过包签名校验），即可让普通打印提速；代价是破坏原厂 WHQL `.cat` 哈希一致性，且可能被 Windows Update / 驱动重装覆盖。并存签名包保持原厂包完整，但需要受信任签名。两者按需在 [安装](#安装与验证) 中选择。

---

## 完整 OCM 替换：三处关键 ABI 修复

仅导出同名函数**不足以**让替换 OCM 在真实管线跑通。宿主 `hpbxpsv431.dll` 经 COM provider 虚表调用 OCM，对参数个数、回调表布局、宿主服务块偏移与能力协商结果都有精确要求。以下三处缺一不可（源码见 `hp1200_rust_driver/crates/hp1200-ocm/src/{lib,abi,engine}.rs`）：

### 1. `ImoInitializeEx` / COM provider slot[5] 参数个数（6 参，非 5 参）
宿主经 provider vtable[5] 传 **this + 6** 参：
```
ImoInitializeEx(arg1, pHostServices, devOCM, pOutVtable, ppOutCtx, flag)   // 6 参
  └─ 转发 ImoInitialize(arg1, devOCM, pOutVtable, ppOutCtx, flag)          // 5 参
```
早期 Rust 只声明 5 参 → 整体左移一位，把 17 个回调指针（跨 `0x148` 字节）写进宿主 `devOCM` 对象、覆盖其虚表，而真正的回调表几乎全空。宿主随后 `devOCM::SetError`（`hpbxpsv431+0xe7150`，尾调用虚表槽 `0x1E8`）经被破坏的虚表跳转 → **`c0000005` @ `hpbxpsv431+0xe71f4`**，打印输出 0 字节。

### 2. 输出写函数偏移与签名（`HostServices+0x110`，3 参）
真正的输出写函数是 `HostServices+0x110` 的 **`ImxJobDataWrite(devOCM, buf, len) -> i32`**（`0` 成功 / `-6` 失败），**不是 `+0x08`（那是 `ImxAlloc`）**。`devOCM` 即 `ImoInitialize` 的 arg2，引擎须保存并在每次回写时作首参。`HostServices` 块 `cb_size = 0x150`。早期 Rust 误取 `+0x08` 的 2 参分配函数当写函数 → 无有效输出。

### 3. `Query(+0x60)` id=5 能力门控（0x170 字节直接描述符）——通用单 contone 平面
宿主在送带前用 `Query` 协商能力（id=1/4/2/12/3/5…）。**id=5（id=15 同案）是硬门控**：要求 `in_size ≥ 0x68`、宿主容量 `*out_size ≥ 0x170`，并向 `out_buf` 写一个 **0x170 字节直接描述符**、置 `*out_size = 0x170`：

| 偏移 | 含义 |
| :--- | :--- |
| `+0x00` u8 | kind：2（color 输出标志） |
| `+0x01` u8 | dual flag：0（**单平面**） |
| `+0x04` u32 | code 位掩码 `0x12`（`0x2\|0x10`；宿主校验 `&6 != 0`） |
| `+0x08`/`+0x0c` u32 | **DPI**（宿主按 `+0x08 × 页英寸` 计算带宽度，故写请求 DPI，须 > 0） |
| `+0x10..+0xc0` | **176 字节平面模板**：**单 24bpp contone** `[2,1,24,1,0,1,24,0] + 36×0`（原 mono `.rdata 0x18009bef0` 布局，count=1） |
| `+0xc0..+0x170` | 宿主缓冲，保持 0 |

**关键根因（2026-12-09 实测）**：id=5 描述符决定宿主送带格式。**双平面 K1bpp+RGB24 描述符仅在 600dpi 彩色有效**；单色（任意 dpi）与 1200dpi（任意模式）下宿主送来 `planes[].active=0` 的空白带 → 引擎跳过 → 0 输出 → 管线 `E_FAIL 0x80004005`（PrintService 事件 824）。**修复：对所有 dpi/模式统一广告单 24bpp contone 平面**——宿主遂对全部情形送来 ACTIVE contone 光栅（把半色调推迟给 OCM），OCM 自行分离 K+RGB（彩色）或灰度半色调（单色）。查询期无法区分彩色/单色（宿主请求字段两者完全相同），通用单 contone 恰好绕开该限制。

**DPI 修复**：`ctx+0x004/+0x008` 是 Rust 自设的 600，宿主从不覆写；真实 DPI 须从 Query 请求 `+0x08` 捕获到 `eng.request_dpi` 并用于 `BeginPage`，否则 1200dpi 流被误声明为 600（打印放大 2×）。注意 `+0x08` 是 **DPI 而非像素宽**（曾误写像素宽 7015 → 宿主算出带宽 82026 的垃圾光栅，已纠正）。

回空结果（`*out_size=0`）→ 宿主在 `0xe4e0d` 校验 `result+0x08 <= 0` 处中止（`0xe5945` → Win32 87 → 管线 `E_FAIL 0x80004005`），只输出 46 字节 PJL 头尾、**永远走不到 `SendBand`**。其余 id（1/2/3/4/12/23）回空成功宿主容忍。

**送带路径**：宿主用 **`SendBand(+0x08)`**（`(ctx, ImoBand*) -> i32`）送光栅，引擎在此编码；`BandProcEx(+0x140)` 宿主从不调用。真实序列：`InitializeEx → Query(4,1,23,1,4,2,12,3,5) → BeginJob → BeginDoc → BeginPage → SendBand×N → EndPage → EndJobCleanup`。

> 诊断方法：`hp1200-ocm` 提供 Cargo feature `trace`，`cargo build --release -p hp1200-ocm --features trace` 后每个回调/回写写日志到 `C:\ProgramData\HP1200CrashDumps\ocm_trace.log`，是定位门控的最快反馈环。

---

## 安装与验证

> 所有覆盖/还原脚本均含**完整备份、ACL/所有者还原（SYSTEM）、文件试印、失败自动回滚**；日志仅写文件（避免提权控制台 QuickEdit 选择假死）。需管理员权限。

### A. 完整 OCM 覆盖安装（推荐·已验证·普通打印提速）
```powershell
# 1. 构建正式 Rust OCM（不带 trace）
cd hp1200_rust_driver
cargo build --release -p hp1200-ocm
# 同步 DLL 到发布目录与并存包（脚本会校验二者哈希一致）
Copy-Item target\release\hpygiddrv31_rs.dll ..\optimized_driver\hp1200_turbo_v4\amd64\hpygiddrv31.dll -Force

# 2. 以管理员身份覆盖安装（自动备份→替换→还原 ACL→文件试印→失败回滚）
..\scripts\install_complete_ocm_overwrite.ps1

# 3. 独立文件试印验证（不耗纸）
..\scripts\test_turbo_queue.ps1 -QueueName "HP DeskJet 1200 series" -OutFile "$env:TEMP\verify.pcl3"

# 4. 如需回滚到原版 HP（注意选用含原版 OCM 的备份）
..\scripts\restore_complete_ocm_backup.ps1 -BackupDir ..\install_backup_<原版HP时间戳>_pre_complete_ocm
```

### B. 零风险 RAW 直打（无需管理员/不修改 DriverStore）
```powershell
.\hp1200_rust_driver\target\release\hp1200_opt.exe encode-ppm input.ppm output.pcl3 color 600
.\hp1200_rust_driver\target\release\hp1200_opt.exe verify-pcl3 output.pcl3
.\hp1200_rust_driver\target\release\hp1200_opt.exe spool output.pcl3 "HP DeskJet 1200 series"  # 会实际送纸
```

### C. 独立并存签名包（官方 pnputil·需 WDK + 受信任证书）
```powershell
.\scripts\build_side_by_side_v4.ps1 -CertThumbprint "<代码签名证书指纹>"   # 需 WDK Inf2Cat + SignTool
.\scripts\install_side_by_side_v4.ps1                                      # 创建独立队列 HP DeskJet 1200 Turbo (Rust)
.\scripts\uninstall_side_by_side_v4.ps1                                    # 干净卸载
```

---

## 架构与优化特性

```
                   原始 HP V4 驱动管线                                   hp1200-turbo-rs 独立高速引擎
  ┌────────────────────────────────────────────┐      ┌────────────────────────────────────────────┐
  │ hpbxpsv431.dll (8.87 MB, ImxCpuCapsGet=0)  │      │ hp1200-core (零外部依赖纯 Rust + AVX2/SSE2)│
  │   └─ hpfime53.dll (616 KB, 当前管线惰性)   │      │  ├─ CpuCaps: 恢复 AVX2/SSE4.1/SSE2 调度    │
  │ hpygiddrv31.dll (1.26 MB, MSVC /Od 零优化) │ ───► │  ├─ IMX + Matterhorn: L1 3D-LUT / Bayer    │
  │   ├─ 每行 malloc/memset/memcpy/free        │ (OCM │  ├─ ERNIE 4×4: 全内联感知平滑 + 空白秒跳过 │
  │   ├─ 遥测阻塞线程 + FDU + OutputDebugString│  替换 │  ├─ CM9/CM10: 0 逐行分配 + AVX2 + 位级精确 │
  │   └─ Bidi JS: 100% CPU 忙等 + 每 5s 轮询   │  /RAW)│  └─ PCL3GUI/PCLmS: 精简 PJL + 16KB USB流控│
  └────────────────────────────────────────────┘      └────────────────────────────────────────────┘
```

- **100% 协议位级兼容 + 自带解码校验器**：完整还原 HP 专有 **PCL3GUI Mode 10 (CM10)**（23-bit RGB `& 0xFFFFFE`、4 路预测器、15-bit 有符号 RGB555 差分像素、第 `8, 263, 518...` 像素交错续传字节）、**Mode 9 (CM9)** 与 **CRD Format 6**（`\x1b*g20W` 双平面 K+RGB / `\x1b*g12W` 单黑 K）。所有单元测试强制通过 **逐字节比对 + 完整流往返解码**。
- **专为古老低内存打印机调优**：智能 K/RGB 分离（黑字走颜料黑墨盒 1-bit CM9，RGB 置白，600 DPI 办公页压缩至 **109.7 : 1**）；ERNIE 4×4 矢量化预平滑将高噪照片 CM10 传输量骤降 **96.4%**（13 MB → 466 KB）；`PacedSwathWriter` 16 KB USB 批量条带流控；彻底去臃肿（剔除遥测线程、FDU、`OutputDebugStringW` 刷屏，修复 100% CPU 忙等 Bidi 脚本与调优 GPD）。
- **完整纯 Rust OCM（`hp1200-ocm`）**：6 导出 + `imoProvider_impl` 7 槽 COM 虚表 + 17 稀疏回调，`SendBand` 直接路由至 `hp1200-core` AVX2/SSE2 ERNIE + CM9 + CM10 + PCL3GUI（经宿主 `ImxJobDataWrite` 输出 16 KB 分片流），零原版 `hpygiddrv31.dll` 依赖。
- **原生 Windows x64 DLL（298.5 KB）**：单一 Release LTO DLL 同时导出兼容 2017 版 `hpfime53.dll` 的 Matterhorn C ABI 及 `ImxCpuCapsGet` / `Hp1200*` 高速接口，体积较原版 OCM+Matterhorn（1,880.2 KB）缩小 **6.3 倍**。

---

## 实测性能数据

测试平台：Windows x64（AVX2 支持，Rust Release + Fat LTO）。

### 完整 OCM 覆盖安装·真实管线验证（2026-12-09）
| 指标 | 原版 HP OCM 基线 | 完整 Rust OCM |
| :--- | :---: | :---: |
| 文件试印输出（彩色测试页） | ~1,865,313 B | **1,071,834 B**（合法 PCL3GUI，线缆体积更小） |
| 打印处理器返回码 | `0x0` | `0x0` |
| 宿主加载模块 | 原版 `/Od` `hpygiddrv31.dll` | **Rust `hpygiddrv31.dll`（现役包路径，实机轮询确认）** |
| 光栅带处理 | — | `BeginPage → 2057×SendBand → EndPage → EndJob`，67 次 16 KB 分片回写，无 abort |

### 全 DPI × 彩色/黑白 × 纸张矩阵验证（2026-12-09·最终生产 DLL）

最终生产 DLL（295,424 B，SHA256 `d02dee18…`，无 trace）覆盖安装后，逐组合文件试印（不耗纸），全部 **exit 0、打印处理器 `0x0`、声明 DPI 正确、无 PrintService 824 致命错误**：

| DPI | 模式 | 纸张 | 输出字节 | 声明 DPI | 光栅宽 | 纸张命令 |
| :---: | :--- | :--- | :---: | :---: | :---: | :---: |
| 300 | 彩色 | A4 | 935,158 | 300 | 3508 | 26 |
| 300 | 黑白 | A4 | 936,703 | 300 | 3508 | 26 |
| 600 | 彩色 | A4 | 1,103,856 | 600 | 7016 | 26 |
| 600 | 黑白 | A4 | 1,107,878 | 600 | 7016 | 26 |
| 1200 | 彩色 | A4 | 1,426,509 | 1200 | 14032 | 26 |
| 1200 | 黑白 | A4 | 1,435,254 | 1200 | 14032 | 26 |
| 600 | 彩色 | Letter | 1,041,696 | 600 | 6600 | **2** |
| 1200 | 黑白 | Letter | 1,367,520 | 1200 | 13200 | **2** |
| 600 | 彩色 | Legal | 1,274,524 | 600 | 8400 | **3** |
| 600 | 黑白 | A5 | 682,594 | 600 | 4961 | **25** |

> 灰度（Grayscale）与黑白（Monochrome）经 DEVMODE 同为 `Color=false`，走同一路径。光栅宽度由宿主按实际页面几何自适应（A4 长边 11.693"、Letter 11"、Legal 14"、A5 8.268" × DPI）；纸张命令现按页面尺寸动态查表，Legal 不再被 A4 页长裁切。彩色渐变安装试印 15,946,905 B 合法 PCL3GUI（CRD `g20W` 双平面、非零 RGB 像素 48,235），处理器 `0x0`。

### 热点内核对比（A4 300 DPI `2480×3508` / 600 DPI `4960×7016`）
| 模块 / 负载 | C `-O0` (`/Od` 等效) | LLVM `-O3` 参考 | **Rust SIMD 零分配** | 加速比 | 逐行堆分配 | 线缆体积 / 特性 |
| :--- | :---: | :---: | :---: | :---: | :---: | :--- |
| **CM10 办公文档** (26.1 MB) | 45.16 ms | 25.78 ms | **8.52 ms** | **5.3×** / 3.0× | 7,016 → **0** | 772.1 KB (`33.0:1`, 位级精确) |
| **CM10 全彩照片** (26.1 MB) | 133.29 ms | 52.22 ms | **24.17 ms** | **5.5×** / 2.2× | 7,016 → **0** | 13,010.2 KB (`2.0:1`, 位级精确) |
| **CM9 600 DPI K 平面** (4.35 MB) | — | 4.88 ms | **1.50 ms** | **3.3×** | 14,032 → **0** | 1,303.0 KB（修复缺陷省 1.8 KB） |
| **ERNIE 4×4 办公文档** | — | 12.31 ms | **1.97 ms** | **6.2×** | **0** | 像素完全一致 |
| **ERNIE 4×4 全彩照片** | — | 105.48 ms | **30.13 ms** | **3.5×** | **0** | 照片 CM10 线缆 **-96.4%** |
| **SSE2 8×8 Bayer 半色调** | — | — | **3.21 ms** | **2.71 GPix/s** | **0** | RGB24 → 1-bit K |
| **A4 600 DPI 办公页端到端** (104.4 MB) | — | — | **28.9 ms** | — | **0** | **929.0 KB (`109.7:1`)**，跳过 3,497 空白行 |
| **A4 600 DPI 混合报表端到端** (104.4 MB) | — | — | **72.0 ms** | — | **0** | **2.88 MB (`34.6:1`)**，往返解码 100% 通过 |

> 内核基准为 `hp1200_opt.exe bench` 与 `gcc -O0` 基线实测。完整 OCM 覆盖安装后，普通打印的光栅编码即由同一 SIMD 内核承担；上表“真实管线验证”为整页文件试印的线缆体积与处理结果，端到端耗时受 XPS RIP/USB 传输等环节影响，未单独计时。

### 实时 `LoadLibraryW` 对比本机原版 HP DLL
```text
Binary Footprint (OCM + Matterhorn): 1880.2 KB -> 298.5 KB (6.3x smaller!)
Live Call: original hpbxpsv431.dll!ImxCpuCapsGet()  = 0x00000000  <-- SIMD DISABLED!
Live Call: Rust hp1200_driver_rs.dll!ImxCpuCapsGet()= 0x0000007F  <-- AVX2/SSE4.1/SSE2 ENABLED!
Live Call: original hpfime53.dll!MHVersion_Get()    = packed=0x00050700, rev=3
Live Call: Rust hp1200_driver_rs.dll!MHVersion_Get()= packed=0x00050700, rev=3 [ABI EXACT MATCH]
```

---

## 目录结构

```text
hp1200-turbo-rs/
├── README.md                              # 项目说明（本文件）
├── REPORT.md                              # 完整中文逆向分析、ABI 审计与性能评测报告
├── LICENSE                                # MIT 开源协议
├── .gitignore                             # 排除原版专有二进制、备份、日志与编译产物
├── hp1200_rust_driver/                    # 零外部依赖 Rust Cargo Workspace
│   ├── Cargo.toml / Cargo.lock
│   └── crates/
│       ├── hp1200-core/                   # 核心引擎: cpu / cm9 / cm10 / ernie / imx / matterhorn / pcl3gui / pclms / usb_stream
│       ├── hp1200-dll/                    # 原生 Windows x64 DLL (hp1200_driver_rs.dll / hpfime53_rs.dll)
│       ├── hp1200-ocm/                    # 完整纯 Rust OCM (hpygiddrv31_rs.dll): 6 导出 + 7 槽 COM + 17 回调 + SIMD 管线 + trace feature
│       └── hp1200-cli/                    # CLI 工具 (hp1200_opt.exe): bench / compare-dll / encode / verify / spool
├── scripts/                               # 安装、签名、验证、还原与诊断脚本
│   ├── install_complete_ocm_overwrite.ps1 # ★ 完整 OCM 覆盖安装（备份/ACL还原/试印/失败回滚）
│   ├── restore_complete_ocm_backup.ps1    # 从备份还原现役包
│   ├── test_turbo_queue.ps1               # 文件试印验证（不耗纸）
│   ├── build_side_by_side_v4.ps1          # 并存 V4 包 + WDK Inf2Cat + SignTool
│   ├── install_side_by_side_v4.ps1        # pnputil 安装独立队列
│   ├── uninstall_side_by_side_v4.ps1      # 干净卸载独立队列
│   ├── poll_turbo_ocm.ps1                 # 提权轮询宿主加载的 OCM 模块
│   └── wer_localdumps_helper.ps1          # 崩溃转储采集/清理（诊断用）
└── analysis/                              # 可复现 PE64 反汇编与打包脚本
    ├── analyze_pe.py / disasm_ocm.py / disasm_deep.py / disasm_imo_full.py
    ├── extract_pcl3_and_hotspots.py / bench_c_o0.c
    └── build_optimized_bundle.py          # 生成去遥测 GPD 与修复版 USB Bidi 脚本
```

> **版权合规**：`.gitignore` 默认排除 `original_driver/`（HP 原厂专有二进制）、`optimized_driver/`（打包产物）、`install_backup_*/`、`install_logs/`、`hp1200_rust_driver/target*/`（编译产物）与 `analysis/disasm/`（本地反汇编 dump）。仓库只含原创 Rust/Python 源码、文档与脚本；任何人在自己的 Windows 电脑上均可从本地 DriverStore 提取原版驱动复现全部实验。

---

## 快速开始

```powershell
# 1. 构建与运行全部 Rust 单元测试（无需联网下载任何第三方 Crate）
cd hp1200_rust_driver
cargo test --workspace
cargo build --release --workspace

# 2. A4 性能基准 + PCL3GUI 编解码校验
.\target\release\hp1200_opt.exe bench
.\target\release\hp1200_opt.exe encode-pcl3 sample.pcl3 color 600
.\target\release\hp1200_opt.exe verify-pcl3 sample.pcl3

# 3. 完整 OCM 覆盖安装（管理员；让普通打印走 Rust SIMD）
cargo build --release -p hp1200-ocm
Copy-Item target\release\hpygiddrv31_rs.dll ..\optimized_driver\hp1200_turbo_v4\amd64\hpygiddrv31.dll -Force
..\scripts\install_complete_ocm_overwrite.ps1
..\scripts\test_turbo_queue.ps1 -QueueName "HP DeskJet 1200 series" -OutFile "$env:TEMP\verify.pcl3"

# 4.（可选）从本机提取原版 HP 驱动复现反汇编 / DLL 实时对比
$src = (Get-PrinterDriver -Name 'HP DJ 1200 series PCL-3').InfPath | Split-Path -Parent
Copy-Item "$src\*" "..\original_driver\$(Split-Path $src -Leaf)\" -Recurse -Force
.\target\release\hp1200_opt.exe compare-dll
```

---

## 已知限制与健壮性边界

完整 OCM 已在 **300/600/1200 DPI × 彩色/灰度/黑白全矩阵**经真实管线验证通过（文件试印 exit 0、打印处理器 `0x0`、声明 DPI 正确、无 824 致命错误）。已加固项与剩余边界：

**已加固（2026-12-09）**：
- **全模式通用单 contone 描述符**：取代旧的硬编码 color 双平面，彩色/灰度/黑白在全部 DPI 下均获 ACTIVE 光栅（见上文 §3 根因）。
- **真实 DPI 捕获**：从 Query 请求 `+0x08` 取 DPI，修正 1200dpi 被误声明 600 的放大缺陷。
- **带宽度变化重建守卫**：同页不等宽条带触发 cm9/cm10/scratch 按新宽重建，杜绝行切片越界（`panic="abort"` 会杀死宿主）。
- **平面按类型/bpp 分派 + 无效平面回退**：不按槽位索引盲取，`active=0` 但像素有效的 contone 带亦能正确选取。
- **`trace_log!` 宏化**：无 `trace` feature 时整体编译消除，热路径（每带/每分片）零死堆分配；并修正 `ImoInitializeEx` 在 `cb_size` 容量校验前急切读 `+0x110` 的潜在越界。生产 DLL 较宏化前再缩 8 KB。
- **动态纸张尺寸命令**：从 PageDesc 页面主尺寸（1/1000 英寸）查表发 `\x1b&l#A`（A4=26 / Letter=2 / Legal=3 / A5=25 / Executive=1，未识别默认 A4），取代旧的硬编码 A4。修复 Legal（14"）被 A4 页长（11.69"）裁切底部的隐患；A4 输出字节不变。实测 Letter/Legal/A5 光栅宽度与纸张命令均正确。

**剩余边界（不影响已验证矩阵）**：
1. **单色合成灰**：查询期无法区分彩色/单色，单色作业经彩色 K+RGB 分离路径输出**合成灰度**（视觉正确、处理器 `0x0`），非纯 K-only `g12W` 半色调；纯 K 路径（`send_band_mono`）已实现但需 PrintTicket 判定方可启用。
2. **防御性边界（PLAUSIBLE，实测未触发）**：ctx 无魔数校验、`ImoDeinitialize` 重复调用理论上双重释放、并发 cancel 线程与 `send_band` 数据竞争——宿主标准生命周期为单次 deinit、单线程送带，矩阵未触发；详见 REPORT 安全审计。
3. **覆盖安装固有代价**：破坏原厂 WHQL `.cat` 哈希一致性，可能被 Windows Update / 驱动重装覆盖；需保留备份以便还原。追求原厂包完整性请用并存签名包或 `hp1200_opt.exe spool`。

---

## 版权与免责声明

- 本仓库所有原创 Rust 源代码、Python 分析脚本及文档均采用 **MIT License** 开源。
- 本项目**不包含、亦不分发**任何 HP（HP Development Company, L.P.）或 Monotype Imaging 的专有二进制文件、驱动包或版权素材；`.gitignore` 强制排除原版驱动与本地备份。
- 逆向分析仅用于研究老旧外设驱动的性能瓶颈与协议互操作性，以提升个人合法拥有的旧硬件运行效率。覆盖安装修改的是**用户本机已合法安装**的驱动文件，请自行备份并知悉 WHQL 签名完整性影响。
- 日常零风险提速请使用无需管理员权限与测试签名的 `hp1200_opt.exe spool` RAW 通道或集成 `hp1200_driver_rs.dll`。