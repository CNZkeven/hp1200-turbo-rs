# HP DeskJet 1200 Series 驱动逆向分析与 Rust 瓶颈重构优化报告

## 修复完成与验证结果（2026-12-10）

> **状态：P1/P2/P3 全部修复并安装现役；PDF/光栅图像黑块亦已修复（见下节），全矩阵 24/24 验证通过。** 本节为最终结论；§5.8 中"剩余攻关 / 当前结论"等段落是修复过程中的历史记录，相关未完成结论已被本节取代（RE 分析本身保留）。

### 三项修复

| 项 | 修复内容 | 验证结果 |
| :---: | :--- | :--- |
| **P1** 可打印宽裁切 | `engine.rs::send_band` 结合宿主几何（`host_geometry`）与 GPD 通用设备边距裁列：每侧 `140×dpi/1200` px（140 单位 = 140/1200 英寸；A4@600 每侧 70px），A4@600 全幅 4961 → 可打印 4821。行 1:1 映射，无转置。 | 全纸张/DPI 像素精确：A4 2411/4821/9642；Letter 与 Legal 2480/4960/9920；A5 1679/3357/6713。 |
| **P2** 彩色保真 | **最终方案（2026-12-10，统一单 contone）**：id=5 对彩色/灰度作业**统一回复单 24bpp contone 模板**（首 u32=2、code `0x12`，原 mono `.rdata 0x9bef0` 布局 `[2,1,24,1,0,1,24,0]+36×0`），宿主对所有内容送 **ACTIVE 24bpp RGB contone**；线缆统一 `g12W` 单 contone，灰度作业在 `send_band_contone` 内按亮度（`0.3R+0.6G+0.1B`）灰度化（`mono_requested` 来自 `cb_begin_doc` 的 `doc+0x18`）。**中间方案（已废弃）**：曾按 kind 分支回双平面 K1bpp+RGB24 并广告 COLOR 模板（首 u32=6、code `0x16`、`+0x10`/`+0xc0` 双份 memcmp），使宿主把光栅图像半色调成 1-bit K → **黑块**；双模板 memcmp 与 K-over-RGB 合成在正常路径不再需要。 | A4@600 GDI 彩色与原版 HP ground truth **逐像素一致**；PDF/光栅图像恢复**全彩**（与原版匹配 ~99.94%，见下节）；灰度 `colored=0` 纯灰阶；24/24 无 abort。 |
| **P3** query 协议保真 | `cb_query` 默认返回 **-2** 且不触碰 `out_size`/`out_buf`（原版 dispatch `0x3c370` → 默认 `0x3d790`）；补齐 PCL-mode 回复：id=4=`req+0x24`（4B）、id=6（8B，`out+4=u16 2`）、id=8=`{8,1,8,1}`（0x10）、id=11=`{0,0x100}`（4B）、id=18=`{req+0x14,req+0x18}`（8B）、id=19=压缩模式默认 `{1,1}`（8B）、id=20=3（4B）；id=1=`req+0x14`；id=5/15=0x170 描述符。 | P3 后全矩阵复验仍 **24/24**，无回归。 |

### 全矩阵验证 24/24

`300/600/1200 DPI × {彩色, 灰度} × {A4, Letter, Legal, A5}` 共 24 组合，经真实 V4 管线 `HP DeskJet 1200 series` 队列逐作业文件抓取（证据：`E:\HCtemp\matrix_capture.log`）。全部 exit 0、无 abort；彩色作业 `colored>0`，灰度作业 `colored=0`；CRD 均为 `g12W` 单 24bpp contone CM10（尾 `0A 01 20 01`），页尾含 FF(0x0C) 走纸弹出 + `ESC E`。

裁剪后的光栅宽（px，已按可打印区裁切）：

| 纸张 | 300 DPI | 600 DPI | 1200 DPI |
| :---: | :---: | :---: | :---: |
| A4 | 2411 | 4821 | 9642 |
| Letter | 2480 | 4960 | 9920 |
| Legal | 2480 | 4960 | 9920 |
| A5 | 1679 | 3357 | 6713 |

### GDI 彩色测试页 A4 @600dpi 参考用例（ground truth 逐像素一致）

| 指标 | 彩色作业 | 灰度作业 | 原版 HP 彩色 |
| :--- | :---: | :---: | :---: |
| 光栅宽 | 4821 | 4821 | 4821 |
| nonwhite_total | 7,285,831 | 7,285,831 | 7,285,831 |
| colored | 6,942,861 | **0** | 6,942,861 |
| neutral_gray | 342,970 | 7,285,831 | 342,970 |

> 彩色作业的 `nonwhite_total` / `colored` / `neutral_gray` 与原版 HP 驱动抓取结果完全一致（像素级同一），证明 P2 最终的单 contone 彩色路径没有引入偏差。

**剩余唯一用户步骤（P0）**：物理出墨试印确认。文件级、像素级与协议级验证均已完成；纸面效果需用户经 `HP DeskJet 1200 series` 队列实际打印确认。

---

## PDF 图像黑块修复（2026-12-10）

### 现象与根因

**现象**：PDF / 光栅图像经真实 V4 管线打印时输出为**整块黑色**（无图像细节、无颜色），而 GDI 矢量纯色测试页打印正常。

**根因**：Query id=5 回复中广告了 **COLOR 双平面能力模板**（平面模板首 u32=6、描述符 code `0x16`），宿主 RIP 据此把**光栅图像半色调化为 1-bit K 平面**（送带为 K 平面 `active=1` / RGB 平面 `active=0`）。OCM 随即输出黑白 1-bit 半色调 → 整块黑色。矢量纯色内容仍以 RGB contone 送达，不受影响——这正是此前纯色测试页通过、真实 PDF 图像却失败的原因。

### 修复

1. **统一采用通用单 24bpp contone 模板**：彩色与灰度作业的 id=5 回复均使用单 contone 描述符——平面模板首 u32=2，即原 mono `.rdata 0x9bef0` 布局 `[2,1,24,1,0,1,24,0]+36×0`，描述符 code `0x12`（`0x2|0x10`）。广告单一 contone 平面后，宿主对**所有内容（含光栅/PDF 图像）**均送 **ACTIVE 24bpp RGB contone**。
2. **线缆格式不变**：仍为单 contone CRD `g12W`；灰度作业在 `send_band_contone` 内按亮度灰度化（`mono_requested` 来自 `cb_begin_doc` 的 `doc+0x18`）。
3. **正常路径不再需要**：双模板 memcmp（code `0x4`）与 K-over-RGB 合成。
4. **Query id=5 保留宿主 PREFILL 头字节**：`+0x00..+0x10`（尤其宿主预填的 `+0x02=0x07`）原样保留，只清零并重写模板区域，不再清空整个 0x170 缓冲区（原版 OCM 从不清空该缓冲区）。

### 验证（真实 V4 管线 PrintToFile 抓取，未物理打印）

| 用例 | colored | neutral_gray | nonwhite_total | 光栅宽 |
| :--- | ---: | ---: | ---: | ---: |
| 彩色图像页（渐变 + 噪声光栅，DrawImage） | 6,468,588 | 2,326,939 | 8,795,527 | 4821 |
| 原版 HP 驱动同图像页 | 6,472,266 | 2,323,297 | 8,795,563 | 4821 |
| 灰度图像页（Rust） | **0** | 8,795,527 | 8,795,527 | 4821 |
| GDI 彩色测试页 A4@600（Rust） | 6,942,861 | 342,970 | 7,285,831 | 4821 |
| GDI 彩色测试页原版 ground truth | 6,942,861 | 342,970 | 7,285,831 | 4821 |

- 图像页与原版匹配约 **99.94%**（微小差异来自渲染 Y-DPI 600 vs 原版 300）；图像现为**全彩**，不再是黑块。
- 全矩阵复验仍 **24/24**：300/600/1200 DPI × 彩色/灰度 × A4/Letter/Legal/A5，无 abort。
- GDI 彩色测试页 A4@600 仍与原版 ground truth **逐像素一致**。
- 单元测试 **3/3** 通过；生产无 trace DLL 已安装（SHA256 前缀 `8d746b6a`）。

---

## 1. 原始驱动定位与备份总览

通过系统打印子系统（`Get-Printer` / `Get-PrinterDriver`）与 Windows DriverStore 扫描，已定位本机连接的 **HP DeskJet 1200 series**（端口 `USB001`）所使用的现役驱动包，并完整备份至工作目录：

- **打印机名称**：`HP DeskJet 1200 series`（硬件 ID：`USBPRINT\HPDeskJet_1200_serieED05`）
- **驱动名称**：`HP DJ 1200 series PCL-3`（版本 `31.01.2001.9295`，`05/24/2022`，Windows V4 XPS 架构）
- **原始 DriverStore 路径**：`C:\Windows\System32\DriverStore\FileRepository\hpygid31_v4.inf_amd64_f2dde855107a5815`
- **工作区完整备份**：`original_driver/hpygid31_v4.inf_amd64_f2dde855107a5815/`（共 32 个文件）

### 核心模块与数据流架构

根据 `hpgid31v4-PipelineConfig.xml` 与 `amd64/hpdj_1200_v4.gpd` 解析，该驱动采用 **Windows V4 XPS 打印筛选器管线 + HP OCM 输出转换模块** 架构：

```
应用 XPS 流 (IPrintReadStream)
   │
   ▼
[1] hpbxpsv431.dll (8,870.1 KB, Monotype/HP XPS RIP + IMX 引擎)
   │  ├── 20+ 布局滤镜 (Booklet / N-Up / Watermark / Scale / Mirror)
   │  ├── IMX 色彩管理 (ImxCmm*) / 半色调 (ImxHalftone*) / 误差扩散 (ImxErrDiff*) / JBIG
   │  └─ 调用 EasyColorLibrary: hpfime53.dll (615.6 KB, 2017 Matterhorn A.07, 当前管线惰性)
   ▼  (COM provider: DrvPopulateFilterServices → ImoInitializeEx → 17 回调)
[2] hpygiddrv31.dll (1,264.6 KB, HP RASTER OCM / IMO)
   │  ├── ERNIE 4×4 预压缩色彩平滑 (5× 7,707B 滤波函数)
   │  ├── PCL3Receiver: 1-bit K 平面 CM9 + 24-bit RGB 平面 CM10 + CRD Format 6
   │  ├── PCLmsReceiver / genPCLm: PDF/PCLm RLE / zlib / JPEG 条带封装
   │  └─ 附带遥测数据库写入线程 (Pepto / HPPdsmqConnector31.exe) 与固件更新检测 (FDU)
   ▼
USB001 (HP DeskJet 1200 series 固件，小内存 host-based PCL3GUI 热发泡喷墨引擎)
   └── 并行 USB 双向状态轮询：hpgid31v4-bidiUSB-CCB.js (66.7 KB)
```

---

## 2. 深度反汇编发现的 7 大核心瓶颈

所有逆向分析脚本及带 IAT/字符串注释的汇编转储已保存于 `analysis/`，可完全复现。

| # | 模块与定位 (RVA) | 反汇编实证问题 | 对古老打印机的负面影响 |
| :-: | :--- | :--- | :--- |
| **1** | `hpygiddrv31.dll` 全核心代码段 | **生产包以 MSVC `/Od`（零编译优化）发布**：前 15 大函数中 11 个呈典型 `/Od` 代码生成（栈访存占比 `[rsp+]` 高达 `0.41`，每函数含高达 `71` 次 `imul rax, 0/1` 常量下标计算，驱动逻辑 **0 条 AVX/SSE 指令**，仅 CRT `memcpy` 含向量指令）。 | 主机端光栅编码与压缩吞吐骤降 5–10 倍，高分辨率（600/1200 DPI）下 CPU 单核长时间满载。 |
| **2** | `CM10::ProcessRow` (`0x12d60`) & `CM10::Compress` (`0x12180`) | ① 每条扫描线 `malloc` + `memset(0xFF)` + 2×`memcpy_s` + `free`（A4 600 DPI 单页 14,032 次堆分配/释放）；② 每行运行时大小端检测 (`0x0A0B`) 与 `div 3`；③ 跳过空白像素时每像素 2 次非内联 `GetPixel` (`0x12c20`)（约 65 指令/像素）；④ 字面量循环内每像素硬件除法 `idiv 255` (`0x18001294f`)。 | 空白占 90% 的办公文档仍消耗数十亿条指令；堆锁竞争与缓存抖动拖慢首字节输出（FPOT）。 |
| **3** | `CM9::ProcessRow` (`0x14190`) & `CM9::Compress` (`0x13660`) | ① 每条 K 平面扫描线 `malloc` + 2×`memset(0)` + 3×`memcpy` + `free` + 第 4 遍标量全零扫描 (`0x14020`)；② 逐字节差分与 RLE 扫描，零 SIMD；③ **`0x1800138fd` 真实压缩效率缺陷**：字面量循环命中种子行退出后仍无条件回退 1 字节，多产出冗余 RLE 令牌。 | 文本黑白页处理冗余拷贝 4 遍，线缆字节量多出冗余编码。 |
| **4** | ERNIE 4×4 平滑 (`0x162c0`, `0x180e0`, `0x19f00`, `0x1bd20`, `0x1db40`) | 5 个 7,707B 克隆函数以 `/Od` 编译，每个 4×4 像素块触发 25+ 次非内联调用（`GetR/G/B`、`IsWhite`、`IsSimilar` 内 3 次 `crt!abs`、`Blend`、16 次 `SetPixel`）；A4 600 DPI 单页高达 5,400 万次函数调用。 | 彩色渐变页 CPU 开销巨大，主机供数断续，老式喷墨机打印头频繁停顿等待。 |
| **5** | `hpbxpsv431.dll` `ImxCpuCapsGet` (`0x3bee0`) | 完整反汇编仅 3 字节：`xor eax, eax; ret`（硬编码返回 `0`）。前 15 大渲染函数（138,272 指令）0 条 AVX，仅 47 条 XMM。 | 彻底屏蔽现代 CPU 的 AVX2/SSE4.1/SSE2，色彩查找表与半色调退化为标量循环。 |
| **6** | `hpfime53.dll` 热点 `0x64025de1` (2017 编译) | 最大函数 13,882B（3,395 指令），`rsp_ratio=0.36`，`xmm=0`，`avx=0`；栈上溢出 60+ 邻域行指针，无空白块快速跳过。 | 开启 `HPEasyColorOn` 时拖慢全页光栅化并增大内存带宽占用（当前管线已移除该 prefilter，惰性）。 |
| **7** | 外围阻塞、配置与 USB Bidi JS | ① 生产路径频繁 `OutputDebugStringW`、1.2 KB 冗余 `@PJL SET JOBATTR`、`CreateThread`+`WaitForSingleObject` 同步写遥测 (`0x449e0`)、注册表触发 `hpygidFwDevUpd31.exe`；② Bidi JS 第 880 行 `sleep()` 为 100% CPU 忙等死循环，`StringFromBytes` $O(N^2)$ 拼接，`requestStatus` 每 5 秒 35 次 `.toUpperCase()`，`len != NaN` 漏洞；③ GPD 在 ≥2.5 GB 内存主机仍锁死 `*Band: 1024` 并启用遥测/FDU。 | 后台轮询与遥测抢占低速 USB 带宽和主机 CPU，诱发卡顿/作业延迟。 |

---

## 3. Rust 重构与古老打印机专项优化设计

项目位于 `hp1200_rust_driver/`（**零外部 Crate 依赖、纯 Rust 2021 + `std::arch::x86_64` AVX2/SSE2 内联指令**，Release `opt-level=3` + `lto="fat"` + `codegen-units=1`）：

1. **运行时 CPU 向量调度 (`cpu.rs`)**：重写 `ImxCpuCapsGet`，动态探测 SSE2/SSSE3/SSE4.1/AVX/AVX2/FMA/BMI2（实机返回 `0x7F`，取代原版 `0x0`）；提供 `is_all_byte`（空白/全零行秒判）、`first_diff_index`（种子行跳越）、`count_byte_run`（RLE 行程扫描）。
2. **零分配、位级精确 SIMD `CM10`/`CM9` (`cm10.rs`, `cm9.rs`)**：完全还原 HP 专有 CM10（23-bit RGB `& 0xFFFFFE`、4 路预测器 `0x60/0x40/0x20/0x00`、15-bit 有符号 RGB555 差分 `0x8000|dr|dg|(db>>1)`、第 `8,263,518...` 像素交错续传字节）；消除逐行 `malloc/free`、冗余 `memset/memcpy`、运行时大小端检测与内循环 `idiv 255`；修复 CM9 `0x1800138fd` 冗余回退缺陷；内置 `decode_cm10_row`/`decode_cm9_row`，单元测试逐字节一致 + 无损/23-bit 往返解码。
3. **矢量化 ERNIE 4×4 预平滑 (`ernie.rs`)**：保持 `0x2ab90` 感知色彩距离（`Y=5R+9G+2B`，`Cr=16R-Y`，`Cb=16B-Y`）与交替舍入混合（`0x2a850`），全内联 + AVX2 4 行空白条带零开销旁路；含噪照片 CM10 线缆 13,010.2 KB → 466.5 KB（**-96.4%**）。
4. **IMX 与 Matterhorn SIMD 内核 (`imx.rs`, `matterhorn.rs`)**：17×17×17 L1 驻留 3D-LUT 四面体插值 CMM（19.6 KB，含 `ink_limit`）；智能 K/RGB 双平面分离（纯黑走颜料黑 1-bit CM9，RGB 置白）；SSE2 8×8 Bayer 有序半色调（2.71 GPix/s）+ 2 行环形蛇形 Floyd-Steinberg；3 行流式分块 Matterhorn 锐化 + PhotoPop。
5. **完整 PCL3GUI/PCLmS 管线与 USB 低内存流控 (`pcl3gui.rs`, `pclms.rs`, `usb_stream.rs`)**：还原 `0x18002fa5f`/`0x18002fc8f` CRD Format 6（`\x1b*g20W` 双平面 / `\x1b*g12W` 单黑）；精简 PJL（剔除 1.2 KB 遥测/记账与调试刷屏），空白行合并 `\x1b*b{n}Y`；`PacedSwathWriter` 16 KB USB 批量块 + 可选 `winspool.drv` RAW 直打；PCLmS 纯 Rust SIMD 白条跳过 + PackBits RLE + 固定霍夫曼 zlib。
6. **原生 DLL (`hp1200-dll`) 与配置/脚本优化**：导出兼容 2017 版 `hpfime53.dll` 的 Matterhorn C ABI 及 `Hp1200*`/`ImxCpuCapsGet`；修复 Bidi JS（保留 UTF-16LE BOM、消除忙等、$O(N^2)$→$O(1)$、`len!=NaN` 漏洞，经 `cscript` 语法验证）；优化 GPD（禁遥测/FDU、`*Band` 4096/8192、禁重复 ZIP 校验）与 Bidi XML（轮询 5s→15s）。
7. **完整纯 Rust OCM (`hp1200-ocm`)**：见 §5——6 导出 + 7 槽 COM 虚表 + 17 稀疏回调，`SendBand` 直接接入 `hp1200-core` SIMD 管线，零原版 OCM 依赖。

---

## 4. 实测性能基准与实时原版 DLL 对比

### 4.1 实时 Win32 `LoadLibraryW` 原版 vs Rust DLL
| 对比维度 | 原版 HP | Rust (`hp1200_driver_rs.dll`) | 改进 |
| :--- | :--- | :--- | :--- |
| 二进制体积 | OCM 1,264.6 KB + Matterhorn 615.6 KB = **1,880.2 KB** | **298.5 KB** | **缩小 6.3×** |
| `ImxCpuCapsGet()` | `0x00000000`（SIMD 关闭） | **`0x0000007F`** | 全面激活 SIMD |
| 向量指令审计 | hpbxpsv Top-15：0 AVX/47 XMM；OCM 0 AVX，11/15 `/Od` | **3,540 SSE/XMM + 110 AVX2/YMM** | 消除 `/Od` 标量瓶颈 |
| `MHVersion_Get()` ABI | `packed=0x00050700, rev=3` | `packed=0x00050700, rev=3` | **ABI 精确一致** |
| `HPMatterhornGetEnhancedRect` | 13.8 KB 栈溢出标量核 | **1024×1024 RGB24 仅 2.55 ms** | L1/L2 流式驻留 |

### 4.2 A4 全页热点内核（300 DPI `2480×3508` / 600 DPI `4960×7016`）
| 热点内核与负载 | C `-O0`/`/Od` | LLVM `-O3` | **Rust SIMD 零分配** | 加速比 | 逐行堆分配 | 线缆压缩与校验 |
| :--- | :---: | :---: | :---: | :---: | :---: | :--- |
| CM10 办公文档 (26.1 MB) | 45.16 ms | 25.78 ms | **8.52 ms** | **5.3×**/3.0× | 7,016→**0** | 772.1 KB (33.0:1) 位级精确 |
| CM10 混合报表 (26.1 MB) | — | 29.63 ms | **9.17 ms** | —/**3.2×** | 7,016→**0** | 2,922.9 KB (8.7:1) 位级精确 |
| CM10 全彩照片 (26.1 MB) | 133.29 ms | 52.22 ms | **24.17 ms** | **5.5×**/2.2× | 7,016→**0** | 13,010.2 KB (2.0:1) 位级精确 |
| CM9 1-bit K (A4 600, 4.35 MB) | — | 4.88 ms | **1.50 ms** | —/**3.3×** | 14,032→**0** | 1,303.0 KB（省 1.8 KB） |
| ERNIE 办公文档 (300) | — | 12.31 ms | **1.97 ms** | —/**6.2×** | **0** | 像素精确；白条秒跳 |
| ERNIE 全彩照片 (300) | — | 105.48 ms | **30.13 ms** | —/**3.5×** | **0** | 合并 543,740 块，CM10 **-96.4%** |
| 3D-LUT 四面体 CMM (300) | — | — | **19.09 ms** | 455.6 MPix/s | **0** | 19.6 KB L1 驻留 |
| SSE2 8×8 Bayer (300) | — | — | **3.21 ms** | **2,713.4 MPix/s** | **0** | RGB→1-bit K |
| Matterhorn 锐化+PhotoPop (300) | — | — | **18.99 ms** | 458.1 MPix/s | **0** | 3 行环形缓冲 |

### 4.3 端到端 PCL3GUI/PCLmS 作业（含 USB 传输预估）
| 负载 | 原始 RGB | 编码耗时 | 线缆体积 | 压缩比 | 跳过空白行 | 预估 USB 传输 (1.5 MB/s) |
| :--- | :---: | :---: | :---: | :---: | :---: | :--- |
| A4 300 办公 (双平面 K+RGB) | 26.1 MB | **7.7 ms** | **318.3 KB** | **80.1:1** | 1,771 | ~207 ms |
| A4 300 办公 (单黑 Bayer) | 26.1 MB | **3.5 ms** | **307.9 KB** | **82.8:1** | 1,771 | ~200 ms |
| A4 300 混合报表 (+ERNIE) | 26.1 MB | **16.3 ms** | **382.6 KB** | **66.6:1** | 1,267 | ~249 ms |
| A4 300 全彩照片 (+ERNIE=14) | 26.1 MB | **48.0 ms** | **502.5 KB** | **50.7:1** | 0 | ~327 ms（未优化约 9 s） |
| A4 600 办公 (双平面) | 104.4 MB | **28.9 ms** | **929.0 KB** | **109.7:1** | 3,497 | ~605 ms |
| A4 600 混合报表 (+ERNIE) | 104.4 MB | **72.0 ms** | **2,950.5 KB** | **34.6:1** | 1,884 | ~1.92 s（往返解码验证） |
| A4 300 混合报表 PCLmS (Flate) | 26.1 MB | **43.0 ms** | **4,315.0 KB** | **5.9:1** | 58 白条带 | 纯 Rust zlib + 精简 PDF |

### 4.4 最终优化效果实测（2026-12-10·release + AVX2 256-bit）

`hp1200_opt bench`（release，宿主 CPU AVX2 256-bit）复测。CM10/CM9 输出与基线**逐位一致**，热路径**零堆分配**：

| 内核 / 负载 | 原版/基线 | **Rust SIMD** | 加速 | 输出 / 压缩比 |
| :--- | :---: | :---: | :---: | :--- |
| CM10 办公文本 (A4 300, 26.1 MB) | — | **8.19 ms** | 2.2–3.2× | 772 KB (33:1) |
| CM10 混合报表 (A4 300, 26.1 MB) | — | **8.95 ms** | 2.2–3.2× | 2,923 KB (8.7:1) |
| CM10 全彩照片 (A4 300, 26.1 MB) | — | **23.01 ms** | 2.2–3.2× | 13,010 KB (2.0:1) |
| CM9 1-bit K (A4 600) | 4.59 ms | **1.25 ms** | **3.7×** | 逐位精确 |
| ERNIE 4×4 预平滑 | — | — | 3.0–5.8× | 全彩照片线缆 13,010→466.5 KB (-96.4%) |
| 端到端 A4 300 办公文本 | — | **7.4 ms** | — | 318 KB (80:1) |
| 端到端 A4 300 混合报表 | — | **15.9 ms** | — | 383 KB (66.6:1) |
| 端到端 A4 300 全彩照片 | — | **46.9 ms** | — | 502 KB (50.7:1) |
| 端到端 A4 600 办公文本 (104.4 MB) | — | **28.1 ms** | — | 929 KB (109.7:1) |

> SIMD 内核吞吐：3D-LUT 四面体 CMM **459 MPix/s**；SSE2 8×8 Bayer 半色调 **2802 MPix/s**；Matterhorn ResSynth+PhotoPop **460 MPix/s**。CM10 基线为原版 7,016 次/页堆分配，Rust 为 0；CM9 基线 14,032 次/页，Rust 为 0。以上为本轮 release 复测的最终数据，§4.2/§4.3 为早期测量。

---

## 5. 完整 OCM 替换：ABI 审计、三处关键修复与真实管线验证

> **结论修正**：早期审计曾认为 `+0x60`/`+0x98`/`+0x08` 回调“尚未完整还原、不足以安全重写完整 OCM”。2026-12-09 经宿主反汇编 + 真实管线 trace 闭环，已**完整实现并验证**纯 Rust OCM 在现役驱动包中跑通普通打印（当日为文件级；彩色保真在 2026-12-10 P2 最终方案（统一单 contone）后达成，PDF/光栅图像黑块随后修复，见文首）。以下为精确 ABI 契约与修复。

### 5.1 宿主调用架构（`hpbxpsv431.dll`，image base `0x180000000`）
- 管线调用 OCM 导出 `DrvPopulateFilterServices`（原 `0x3a60`）：经 `IPrintPipelinePropertyBag->vtable[3]`(+0x18 AddProperty) 写入属性 `L"MonotypeImaging_Provider"` = `VARIANT{vt=0(VT_EMPTY), punkVal=&imoProvider_impl}`。**vt=0 与原版一致**（VariantInit 后未显式写 vt）。
- 宿主 acquire（`0x2ea00`）：`GetProperty`(+0x20) → `QueryInterface(IID {8da7534c-bdba-4e5f-96b6-e3ac1c57c1ae})` 取得 provider；编排层构建 `cimDevice`(vtable `0x5d9db0`) 内含 `devOCM`(ctor `0xdb860`, vtable `0x6090d0`)。
- `devOCM` ctor 分配 **0x188 字节 session**(vtable `0x608c40`)：`+0x08`=devOCM，`+0x30`=OCM ctx，`+0x38`=provider，**`+0x40..+0x188` = 0x148 字节零初始化回调表**（memset `r8d=0x148` @`0xdbb78`），布局 == 原版 17 稀疏写入 == Rust `CB_OFF_*`。
- 宿主把每个回调槽包成 session 虚表方法：`mov rax,[session+0x40+cb_off]; mov rcx,[session+0x30]=ctx; jmp rax`。关键 wrapper：SendBand(+0x08)→`0xddad0`、Query(+0x60)→`0xdc820`/`0xe6940`、BeginJob(+0xD0)→`0xe4620`、BeginPage(+0xD8)→`0xe7770`、EndPage(+0x58)→`0xe8540`、EndJobCleanup(+0x40)→`0xe4640`。
- 所有回调返回经 **`devOCM::SetError` 派发器 `0xe7150`**：按 `imoStatus+13` 查跳转表 `0xe71fc` 映射 Win32（0→0，-1→31，-2/-10→50，-4→8，-5/-11→87，-6→122，-12→0x20000006…），存 `devOCM+0x160`，尾调用 `vtable[61]`(+0x1E8)=`0x1ba90`。失败作业最终由管线 surfaced 为 **`E_FAIL 0x80004005`** 并终止（PrintService 824/842）。

### 5.2 修复①：`ImoInitializeEx` / provider slot[5] 参数个数（6 参）
原版 provider slot[5] thunk `0x39e0` 取 **this+6** 参并转发 6 参给 raw `ImoInitializeEx`(`0x3b10`)；后者校验 a2(`cb_size` vs `0x150`)、拷贝服务块到全局 `0x124a20`，再调 `ImoInitialize(a1, a3, a4, a5, a6)`（丢弃 a2）。raw `ImoInitialize`(`0x471d0`) 为 **5 参**，null 校验 4 指针，写 17 回调到 arg3 表、写 `*ppOutCtx` 到 arg4。

| Ex 参 | 寄存器/栈 | 含义 | 转发到 Init |
| :--- | :--- | :--- | :--- |
| a1 | rcx | UTF8 路径/名 | arg1 |
| a2 | rdx | `HostServices*` | （仅拷贝，不转发） |
| **a3** | r8 | **`devOCM*` 宿主对象** | **arg2** |
| a4 | r9 | `pOutVtable`(cb 表) | arg3 |
| a5 | stack | `ppOutCtx` | arg4 |
| a6 | stack byte | flag | arg5 |

**早期缺陷**：Rust `provider_initialize_ex`/`ImoInitializeEx` 只声明 5 参 → a3(devOCM) 被当 `p_out_vtable`、a4(真 cb 表) 被当 `pp_out_ctx`。`ImoInitialize` 遂把 17 回调指针写进 **devOCM+0x00..0x140**（覆盖其 vtable），真 cb 表仅 slot0 被写。宿主见空表 → 卸载 Rust DLL → `devOCM->vtable` 悬空 → 下次 `SetError` 在 `0xe71f4` `jmp [rax+1E8h]`（rax=被覆盖的代码地址）→ **`c0000005`**。两份全内存 dump 与 cdb 分析佐证（rax=`hpygiddrv31+0x5540`，`[rax+1E8]` 为代码字节）。

**修复**：`provider_initialize_ex(this,a1..a6)` 与 `ImoInitializeEx(arg1,hs,devOCM,vt,ppctx,flag)` 均 6 参，转发 `ImoInitialize(arg1,devOCM,vt,ppctx,flag)`。

### 5.3 修复②：输出写函数 `HostServices+0x110`（3 参）
`HostServices` 块 `cb_size=0x150`，41 个函数指针：**`+0x08`=ImxAlloc**（2 参 thunk `0x3ba0`→全局 `0x124a28`，分配点 `0x3c582` 等），**`+0x110`=ImxJobDataWrite**（3 参 thunk `0x3bd0`→全局 `0x124b30`）。写函数实现 `0xef9e0`：`mov rcx,[rcx+0x158]`（devOCM+0x158=真实数据 sink）→ `sink->vtable[0xb0](buf,len,&written)` → `written==len ? 0 : -6`。

`devOCM` 来源链：`ImoInitialize` arg2 → ctor `0x39e10` → jobctx ctor `0x41030` 存 `[jobctx+0x7c8]`(`0x41094`)；sink getter `0x2c820` 返回之；lazy setter `0x2dc30` 缓存到 `receiver+0x1008`；写点 `0x46e6b`(直写)/`0x46cb9`(flush) 均 `mov rcx,[receiver+0x1008]` 作首参。

**修复**：`ImxJobDataWriteFn = fn(dev_ocm:*mut c_void, buf:*const u8, len:u32)->i32`；引擎保存 `devOCM`(=Init arg2)，`flush_chunk` 调 `wfn(dev_ocm, buf, len)`，`rc<0` 失败；写函数缺失/devOCM 空时返回错误而非静默丢弃。

### 5.4 修复③：`Query(+0x60)` id=5 能力门控（0x170 字节描述符）

> **2026-12-10 最终更新（P2/P3）**：本节记录的 2026-12-09 方案（统一广告单 contone 模板、其余 id 回空）在 P2 阶段一度改为按色彩模式选 COLOR/MONO 双模板（彩色首 u32=6、code `0x16`、`+0x10`/`+0xc0` 双份），但该双平面模板会让宿主把光栅图像半色调为 1-bit K 平面而打印**黑块**，**已废弃**。**最终实现恢复统一单 24bpp contone 模板**（首 u32=2、code `0x12`，即原 MONO `.rdata 0x9bef0` 布局），彩色/灰度同一模板，宿主对所有内容送 ACTIVE RGB contone；灰度在 OCM 内亮度化。Query id=5 另保留宿主 PREFILL 头字节、只重写模板区域。`cb_query` 默认返回 -2 并补齐精确 id 回复（P3）。详见文首"PDF 图像黑块修复（2026-12-10）"。

宿主带循环（`0xdeaXX–0xdfXXX`）经 session slot25 Query wrapper 调 `cb_query`。**id=5 调用点 `0xe4d58`**：query_id=5、in_size=`0x68`(104=sizeof ImoBand)、out_buf=`devOCM+0xb48`。**结果校验 `0xe4e0d–0xe4e90`**：`status!=0`→abort；`result+0x08<=0`→abort(`0xe4e24`)；`+0x0c<=0`→abort；`(result+0x04 & 6)==0`→abort；`+0x10/+0x14/+0x18` 须等于宿主请求参数、`+0x1c` 计数与 `+0x20` 数组须 memcmp 匹配。abort 目标 `0xe5945` → Win32 87 → `E_FAIL`。

原版 handler `0x3cd0b`（dispatcher `0x3c370`，跳转表 `0x3d7b8`，id=15 同案）：要求 `in_size>=0x68`(否则 -4)、`*out_size>=0x170`(否则 -5)，写 **0x170 字节直接描述符**、`*out_size=0x170`(`0x3d219`)、rc=0。布局：`+0` 页面方向（当时记为 1=mono/2=color；后续实证为 **1=纵向/2=横向**；原版经模板首 u32 与 QueryColor 区分色彩，最终 Rust 实现统一单 contone，见文首）、`+1` dual flag、`+4` code 位掩码（无条件 `|0x2`，能力 `|0x18`/`|0x10`）、`+8/+c` dims（receiver 几何 `0x2c6a0`）、`+0x10..+0xc0` **176 字节平面模板**（`rep movsb`，color `.rdata 0x9bfa0`、mono `0x9bef0`），`+0xc0..+0x170` 不写（宿主零初始化，`0x3d1da` 测 `+0xc0==0`）。

模板常量（44×u32=0xb0）：
- **COLOR** `0x9bfa0`：`[6,1,24,2,3,2,1,0,0,0,1,24] + 32×0`
- **MONO** `0x9bef0`：`[2,1,24,1,0,1,24,0] + 36×0`

> **最终选择（2026-12-10）**：Rust OCM 对彩色与灰度作业**统一使用 MONO 单 contone 模板**（`0x9bef0` 布局、首 u32=2、code `0x12`）；COLOR 双平面模板（`0x9bfa0`、首 u32=6、code `0x16`）为已废弃的中间方案——它会使宿主把光栅图像半色调成 1-bit K，导致整块黑色（见文首"PDF 图像黑块修复"）。

其余 id：1(`0x3d224`,u32 config,*out_size=4)、4(`0x3d411`,u32=ctx+0x24=0x7e0a5,*out_size=4) 有真实 handler 但宿主容忍空；2/3/12/23→default `0x3d790`(返回 -2 unsupported，不写、不动 out_size)，宿主亦容忍。**唯 id=5 是硬门控**。

**早期修复**：`cb_query` 对 id=5/15 写 0x170 **color 双平面**描述符（kind=2、dual=1、code=`0x2|0x18`、color 模板），`*out_size=0x170`；其余 id 回空成功。此版仅 **600dpi 彩色**跑通。

**根因发现与中间修复（2026-12-09 实测；最终方案见文首）**：id=5 描述符决定宿主送带格式。**双平面 K1bpp+RGB24 描述符仅在 600dpi 彩色有效**；单色（任意 dpi）与 1200dpi（任意模式）下宿主送来 `planes[].active=0` 的空白带 → 引擎跳过 → 0 输出 → 管线 `E_FAIL 0x80004005`（PrintService 824）。查询期**无法区分彩色/单色**（宿主请求 selector/depth/devOCM+130/+1b8/+164、ctx+904/+a8c 两者完全相同；原版 is_mono `0x3fbf0` 字符串比较与 mode getter `0x39bd0` 读 ctx+904，但宿主不写 Rust ctx+904）。

**2026-12-09 方案：对所有 dpi/模式统一广告单 24bpp contone 平面**（kind=2、dual=0、code=`0x2|0x10`=0x12、模板 `[2,1,24,1,0,1,24,0]+36×0`，即原 mono `.rdata 0x9bef0` 布局 count=1）。宿主遂对全部情形送来 **ACTIVE 单 contone 光栅**（把半色调推迟给 OCM）。id=5 门控为 mode-agnostic（host-mono-abi），不会 abort；memcmp 校验的是 OCM 自身首页配置的页间一致性。此方案在 P2 阶段一度被双模板方案取代；双模板导致光栅图像被宿主半色调成 1-bit K 而打印**黑块**，**最终于 2026-12-10 回归本方案**作为最终实现（彩色/灰度统一单 contone，灰度在 OCM 内亮度化），见文首"PDF 图像黑块修复（2026-12-10）"。

**DPI 修复**：描述符 `+0x08` 是 **DPI 而非像素宽**（宿主按 `+0x08 × 页英寸 11.693` 算带宽：写 600→7016，曾误写像素宽 7015→宿主算出 82026 垃圾光栅，已纠正）。真实 DPI 须从 Query 请求 `+0x08` 捕获到 `eng.request_dpi` 用于 `BeginPage`——`ctx+0x004/+0x008` 是 Rust `ImoCtx::new` 自设的 600，宿主从不覆写，否则 1200dpi 流被误声明 600（打印放大 2×）。页面主尺寸（1/1000 英寸）在请求 `+0x10`=11693、`+0x14`=8268；全幅像素宽 = `11693×dpi/1000`（300→3508、600→7016、1200→14032）。（P1 修复后最终为可打印宽 2411/4821/9642，见文首。）

### 5.5 真实管线 trace 验证（2026-12-09）

> 注：本节为 2026-12-09 修复过程的 trace 记录（含当时 7016 全幅宽度）；P1/P2/P3 最终验证见文首。

`hp1200-ocm` Cargo feature `trace` 逐回调/回写写日志。修复后真实序列：
```
DrvPopulateFilterServices add_prop rc=0
ImoInitializeEx cb_size=0x150 write_fn=Some → ImoInitialize OK rc=0
cb_query id=4,1,23(×3) → cb_begin_job rc=0 → cb_begin_doc
cb_query id=1,4,2,12,3 → cb_query id=5 capacity=0x170 → wrote 0x170 desc rc=0
cb_begin_page w=11693 h=8268 dpi=600×600 rc=0
engine.send_band ×2057（w=7016 h=47 条带）→ flush_chunk ×67（16 KB 分片，rc=0）
cb_end_page rc=0 → cb_end_job_cleanup rc=0   （无 cb_abort）
```
- 文件试印输出 **1,071,834 B** 合法 PCL3GUI（`@PJL ENTER LANGUAGE=PCL3GUI`），原版基线 ~1,865,313 B；打印处理器返回 `0x0`；提权轮询确认 `printfilterpipelinesvc` 加载现役包内 Rust `hpygiddrv31.dll`。
- 正式无 trace 版 DLL：292,864 B，SHA256 `647935CBD6651FDEF29830F2BFFE9E0B8E6DA9FD8ED2DE5BB90962644F087FFC`；与 trace 版输出哈希一致（`f5b31aec…`），证明日志不影响光栅。
- 诊断资产（均为本地、不入库）：cdb 崩溃分析 `install_logs\crash_analysis_20261209_003324.txt`（保留）；宿主/OCM 反汇编 `analysis\hpbxps_wrapper_all.asm`、`analysis\ocm_query_impl.asm`（`.gitignore` 排除，本地经 `analysis/*.py` 复现）。原始崩溃 dump（`printfilterpipelinesvc.exe.44552/46416.dmp`，约 191 MB）与 `ocm_trace.log` 已于收尾清理删除，结论已固化于本报告与 `crash_analysis`。

### 5.6 全 DPI × 彩色/黑白 × 纸张矩阵验证（2026-12-09·文件级）

> **2026-12-10 注**：本表为 2026-12-09 文件级记录，光栅宽 7016/14032 等为宿主未裁切的全幅宽度；P1 修复后为可打印宽（A4 2411/4821/9642，Letter/Legal 2480/4960/9920，A5 1679/3357/6713）。当时彩色/灰度走同一单 contone 路径；P2 中间版曾改双模板（导致图像黑块），最终回归单 contone 并实现彩色保真、灰度纯灰阶（见文首"PDF 图像黑块修复"）。最终 24/24 结果见文首。

2026-12-09 生产 DLL（**295,424 B**，SHA256 `d02dee1851528fde7787de2ec86c8d57db31c9b967b8b17c1ab52a1e0e52635f`，无 trace）覆盖安装后，宿主 `printfilterpipelinesvc` 实机加载现役包内 Rust `hpygiddrv31.dll`（模块轮询 HIT 确认）。逐组合文件试印（`scripts\test_grayscale_1200.ps1`，per-job DEVMODE 控 DPI/Color/PaperSize，不耗纸、不改队列默认），全部 **exit 0、打印处理器 `0x0`、声明 DPI 正确、无 PrintService 824**：

| DPI | 模式 | 纸张 | 输出字节 | 声明 DPI | 光栅宽 | 纸张命令 |
| :---: | :--- | :--- | :---: | :---: | :---: | :---: |
| 300 | 彩色 | A4 | 935,158 | 300 | 3508 | 26 |
| 300 | 黑白 | A4 | 936,703 | 300 | 3508 | 26 |
| 600 | 彩色 | A4 | 1,103,856 | 600 | 7016 | 26 |
| 600 | 黑白 | A4 | 1,107,878 | 600 | 7016 | 26 |
| 1200 | 彩色 | A4 | 1,426,509 | 1200 | 14032 | 26 |
| 1200 | 黑白 | A4 | 1,435,254 | 1200 | 14032 | 26 |
| 600 | 彩色 | Letter | 1,041,696 | 600 | 6600 | 2 |
| 1200 | 黑白 | Letter | 1,367,520 | 1200 | 13200 | 2 |
| 600 | 彩色 | Legal | 1,274,524 | 600 | 8400 | 3 |
| 600 | 黑白 | A5 | 682,594 | 600 | 4961 | 25 |

- 灰度（Grayscale）与黑白（Monochrome）经 DEVMODE 同为 `Color=false`。（2026-12-10 P2 修复后，灰度作业在 OCM 内按亮度灰度化后输出单 contone，`colored=0` 纯灰阶；见文首。）
- 光栅宽度由宿主按实际页面几何自适应（A4 长边 11.693"、Letter 11"、Legal 14"、A5 8.268" × DPI）；**动态纸张命令**修复 Legal 被 A4 页长裁切隐患，A4 输出字节不变。（P1 修复后最终光栅宽为可打印宽，见文首；本表 7016 等为全幅历史值。）
- 2026-12-09 彩色渐变试印 **15,946,905 B** 合法 PCL3GUI（当时 CRD `g20W` 双平面、非零 RGB 像素 48,235），处理器 `0x0`；最终线缆已统一为原版 `g12W` 单 24bpp contone。
- 9 个 workspace 单元测试全过（CM9/CM10 位级精确 + 往返解码、PCL3GUI 双模式端到端、ERNIE 精确匹配、完整 OCM 生命周期、COM provider QI/AddRef/Release/卸载）。

### 5.7 生产加固（2026-12-09）

| 加固项 | 修复 |
| :--- | :--- |
| 通用单 contone 描述符（2026-12-09，2026-12-10 最终保留） | 取代硬编码 color 双平面，全 dpi/模式获 ACTIVE 光栅（§5.4 根因）；P2 中间版曾改为按色彩模式选 COLOR/MONO 模板，因光栅图像黑块废弃，最终回归单 contone（首 u32=2、code `0x12`） |
| 真实 DPI 捕获 | Query 请求 `+0x08` → `eng.request_dpi`，修正 1200dpi 误声明 600 |
| 带宽度变化重建守卫 | 同页不等宽条带触发 cm9/cm10/scratch 按新宽重建，杜绝行切片越界（`panic="abort"` 杀宿主） |
| 平面按类型/bpp 分派 + 回退 | 不按槽位盲取；`active=0` 但像素有效的 contone 带亦正确选取 |
| `trace_log!` 宏化 | 无 trace 时整体编译消除，热路径零死堆分配；生产 DLL 再缩 8 KB |
| `ImoInitializeEx` 容量校验前置 | 先验 `cb_size>=0x118` 再读 `+0x110`，杜绝短宿主块越界读 |
| 动态纸张尺寸命令 | PageDesc 主尺寸查表发 `ESC&l#A`（A4/Letter/Legal/A5/Executive，默认 A4） |

> **2026-12-10 追加（均已验证）**：P1 可打印宽裁切（`send_band`，每侧 `140×dpi/1200` px）；P2 彩色保真最终方案（id=5 统一单 24bpp contone 模板，首 u32=2、code `0x12`，宿主对所有内容送 ACTIVE RGB contone；灰度在 OCM 内亮度化）；P3 query 协议保真（默认 -2 + 精确 id 回复）。**PDF/光栅图像黑块随后修复**——双模板中间方案废弃，回归单 contone 并保留宿主 PREFILL 头字节（见文首"PDF 图像黑块修复（2026-12-10）"）。全矩阵 24/24，见文首。

### 5.8 空白打印根因与修复（2026-12-10·物理连接后实测）

> **2026-12-10 最终状态更新**：本节 4 项空白根因修复（纵向单 contone、FF 弹出、原版页面设置、两个 `*o5W`）均已保留并生效；下方"剩余攻关（彩色保真 + 精确可打印宽 4821）"与"当前结论"为当日中间状态，P1/P2/P3 与 PDF 图像黑块修复已于同日完成并经 24/24 矩阵验证，详见文首"修复完成与验证结果（2026-12-10）"与"PDF 图像黑块修复（2026-12-10）"。

**关键教训：文件试印 `exit 0` / 打印处理器 `0x0` ≠ 物理出墨。** §5.6 的全矩阵"验证"只证明文件级 PCL3GUI 合法、处理器成功返回；打印机物理连接后实测**纸面全白**。把原版 HP OCM（从 PCC cab `hpygid31_v4.inf_amd64_f2dde855107a5815.cab` 用 `expand -F:*` 还原，SHA `1d03de38…`）与 Rust OCM 分别覆盖安装、对同一测试页 `PrintToFile` 抓取字节流逐命令对比，定位出 4 个致命差异：

| # | 原版 ground truth | 旧 Rust（空白） | 后果 |
| :-: | :--- | :--- | :--- |
| 1 | 光栅宽 **4821**（A4 纵向**可打印**短边 8.035"×600） | **7016**（横向长边 11.693"×600） | 光栅宽远超纵向可打印区，打印机无法成像 → 空白 |
| 2 | 页尾 `ESC*rC` + **FF(0x0C 走纸弹出)** + `ESC E` + UEL | `ESC*rC` + `ESC&l-2H`（**无 FF**） | `&l-2H` 是页面设置命令非弹出；缺 FF 页面从未成像/弹出 |
| 3 | **单 24bpp contone**（CRD `ESC*g12W`，尾 `0A 01 20 01`），彩色/灰度皆然，打印机自行半色调/分色 | 双平面 K+RGB（CRD `g20W`） | 此固件不支持双平面 contone 描述 |
| 4 | 两个设备配置载荷 `ESC*o5W[0D 03 00 03 EC]`、`ESC*o5W[0B 01 00 00 00]`（彩色/灰度相同） | **完全遗漏** | 打印机接受光栅所需的设备配置缺失 |

**原版页面设置完整字节序列**（彩色与灰度一致，已抓取实证）：
`ESC E | &l0S | &l1H | *o5W[0D 03 00 03 EC] | *o0M | &l26A | &l0M | *o5W[0B 01 00 00 00] | &u600D | *t600R | *g12W[06 07 00 01 0258 0258 0A 01 20 01] | *r4821S | &l-2H | *r1A | *p0Y`，随后光栅行（顶边距由 `*b#Y` 跳过承载）。

**已实施修复**（`engine.rs` / `pcl3gui.rs` / `lib.rs`，生产 DLL SHA `EE698B6E47FC`）：
- `begin_page` 统一 `ColorMode::SingleContone`；`send_band_contone` 单 CM10 24bpp contone 平面；CRD `g12W` 尾 `0A012001`。
- 页面设置按上述原版序列重排，补回两个 `*o5W` 配置载荷；光标改 `*p0Y`（旧 `*p242Y` 会与首带 Y 偏移双重计数顶边距）。
- 页尾改 `ESC*b0V + ESC*b0W + ESC*rC + FF + ESC E`（原版在 End Raster 前发零长 `*b0V`/`*b0W` flush 行终止光栅平面序列；核心编码器 `encode_page_pcl3gui` 尾部同步修正 FF+`ESC E`）。
- 描述符 `kind=1`（经验证 kind=1→宿主取**纵向短边**、kind=2→**横向长边 7016**）。
- 严格解码器 `verify_and_decode_pcl3gui` 升级：识别 `ESC E` 复位、FF/控制字节、`*o#W` 载荷、`*p#Y`，并按 CRD 压缩方法字节（`0x0A`=CM10 contone / `0x09`=CM9 mono K）区分 `planes==1` 的两种单平面；新增单 contone **像素级精确往返测试** + OCM 生命周期 ground-truth 字节断言（两个 `*o5W`、`*p0Y`、FF）。

**验证**：现役 DLL（SHA `470283110D0D`）抓取彩色测试页 `hp1200_opt.exe verify-pcl3` → `515205 B → 4961px@600dpi、1 平面、93955 行解码成功`，含非白墨行、V=1（页尾 `*b0V`）、FF=72、`ESC E`×2、两个 `*o5W`、`*p0Y`。流结构完整合法、端到端可解码。

**剩余攻关（历史记录·已由 P1/P2 解决）**：实测 kind=1 与 kind=2 下彩色/灰度测试页输出**字节相同**→宿主当时按**单色** contone 渲染；光栅宽 4961（全幅短边）而非原版 4821（可打印幅）。子代理深度反汇编纠正了几何模型：

- **`+0x670` 非指针、非 8035**：它是 **receiver 对象**（`=[inner_engine+0x8]`，非 `devOCM`）上的内联 QWORD `{u32 dpi_x, u32 dpi_y}`，600dpi 时 `0x0000025800000258`=(600,600)，由 OCM 自身分辨率设置写入（`0x412e9/0x412f8` 写 0x258）。CRD 字节 4–7 的 `02 58 02 58` 即此 QWORD。`0x73804` 的 `[rbp+0x670]` 是栈 cookie 非几何。
- **描述符 `+0x08`=X-DPI（控带宽）、`+0x0c`=Y-DPI（控行高/行数）**：故仅改 `+0x0c` 测宽度必然"无效"（它控行数）。RIP 页坐标系旋转：`BeginPage` 得 `PageDesc w=11693`（长边作"宽"）、`h=8268`，宿主光栅本为横向 7016×4961；**原版 OCM 将其转置/裁切为打印机纵向 4821 宽**。
- **4821 来自可打印 rect**（`receiver+0x678` 的 16 字节 rect，由 `0x42dd0` 从宿主 band/page 描述符 `[desc+8]` 拷入；`StartRaster 0x301d0` 算 `width=rect.x1-rect.x0=4821`），**非** Query 描述符、**非** `+0x670`。A4 可打印宽 8035 mils 源自 GPD `*PrintableArea`（1/1200 英寸单位）。
- **彩色标志在 `receiver+0x914`**（`+0x904`=PCL/PCLmS 设备语言，非彩色）。单独使用完整 COLOR 模板（`0x9bfa0`，`[0]=6,[3]=2` 双平面）会**挂起宿主打印管线**（实测 FIX_COLOR 作业卡死）——彩色需 `receiver+0x914` 标志 + 可打印 rect 裁切协同，非仅模板。
- 宿主带宽双路径 `0x43c30`（r8d==1，常数 1/25.4 mm→inch）/`0x43d8c`（r8d==0，常数 25.4）；几何经 `0xe47a1 [rdi+0x140]->vtable[0x10]` getter 取得。

**当时结论（已被 2026-12-10 修复取代）**：kind=1 已让宿主送**纵向 4961 宽**带（短边全幅），距原版 4821 仅差**可打印裁切**（去左右各~70px 边距）；彩色需还原 `receiver+0x914` 设置 + 模板协同。当时正在向子代理索取完整转置/裁切算法、rect 布局与彩色 setter 配方。

> **最终解决（2026-12-10）**：彩色链路的正确终点是**统一单 24bpp contone**——早期 `cb_query_color` 忽略 kind 恒回单平面会挂起宿主双平面管线；P2 中间版改按 kind 分支并广告 COLOR 双平面模板（首 u32=6、code `0x16`），虽使 GDI 纯色测试页通过，却让宿主把光栅图像半色调为 1-bit K 平面而打印**黑块**，故废弃。最终 id=5 对彩色/灰度统一回复单 contone 模板（首 u32=2、code `0x12`），宿主对所有内容送 ACTIVE RGB contone，`send_band_contone` 直接输出单 contone、灰度按亮度化；彩色与原版 ground truth 逐像素一致，PDF/光栅图像恢复全彩。P1 未依赖 StartBlock rect，而是在 `send_band` 以 GPD 通用边距 `140/1200"` 每侧裁列，A4@600 4961→4821，全纸张/DPI 像素精确。P3 query 保真同步落地。全矩阵 24/24 通过（文首）；物理出墨（P0）仍待用户试印确认。

---

## 6. 部署指南

### 6.1 完整 OCM 覆盖安装（已验证·普通打印提速）
`scripts\install_complete_ocm_overwrite.ps1`（管理员）：校验包/ release DLL 哈希一致 → 基线文件试印 → 完整备份现役包 → 停 spooler/结束筛选器宿主 → `takeown`+`icacls` 授权 → 替换 `hpygiddrv31.dll`/GPD/Bidi、移除冗余 `hpfime53_rs.dll` → `icacls /reset /t` + `Set-Acl`(SeRestorePrivilege) 还原 SYSTEM 所有者 → 哈希校验 → 启 spooler → 模块轮询 + 文件试印 → **失败自动回滚**（回滚前重新 takeown）。日志仅写文件，规避提权控制台 QuickEdit 选择假死。
- 还原：`scripts\restore_complete_ocm_backup.ps1 -BackupDir <含原版OCM的备份>`。
- 验证：`scripts\test_turbo_queue.ps1 -QueueName "HP DeskJet 1200 series" -OutFile <file>`（PrintToFile，不耗纸，校验 PCL3GUI）。
- **注意**：覆盖安装破坏原厂 WHQL `.cat` 哈希一致性，可能被 Windows Update/驱动重装覆盖；务必保留备份。最新备份可能含 trace/中间态 Rust OCM，回滚到原版须选含原版 `1d03de38…` 的备份或 `original_driver/`。

### 6.2 零风险 RAW 直打
`hp1200_opt.exe encode-ppm/encode-pcl3 → verify-pcl3 → spool`，绕过 V4 管线，无需管理员/testsigning/不修改 DriverStore。

### 6.3 独立并存签名包（官方 pnputil）
`scripts\build_side_by_side_v4.ps1`（WDK `Inf2Cat` 生成 `.cat` + `SignTool` 签名，**仅签 catalog**，签 DLL 会破坏 Inf2Cat 哈希）→ `install_side_by_side_v4.ps1`（校验 `Get-AuthenticodeSignature` Valid → `pnputil /add-driver` → `Add-PrinterDriver`/`Add-Printer` 独立队列 `HP DeskJet 1200 Turbo (Rust)`）→ `uninstall_side_by_side_v4.ps1`。需受信任代码签名证书；PowerShell `New-FileCatalog` 不是合法驱动目录。

### 6.4 ACL 热替换教训
`icacls /save` 路径相对父目录，`/restore` 会重复拼接包目录；正确做法：替换后 `icacls <pkg> /reset /t` 恢复继承 DACL，再 `Set-Acl`（启用 `SeRestorePrivilege`）把 owner 设回 `NT AUTHORITY\SYSTEM`（`takeown` 会把 owner 改成当前用户；`icacls /setowner` 可能拒绝访问且返回 0）。

---

## 7. 安全审计与健壮性边界

完整 OCM 已在 **300/600/1200 DPI × 彩色/灰度 × A4/Letter/Legal/A5 全矩阵**完成 **24/24 最终验证**（文首）。Rust 安全审计（`panic="abort"` 下任何 panic 直接杀死宿主，`catch_unwind` 无效）项与当前状态：

| 级别 | 风险 | 触发 | 状态 / 处置 |
| :--- | :--- | :--- | :--- |
| 高 | 带宽度变化未重建编码器/scratch | 同页不等宽条带 | **已修复**：`ensure_raster_started` 检测 `w!=page_width` 即重建 cm9/cm10+resize scratch/gray_buf |
| 高 | 平面按槽位而非类型分派 | K 在 planes[1]/RGB 在 planes[0] | **已修复**：按 `active`+`plane_type`/`bpp` 分类，含 `active=0` 有效 contone 回退 |
| 高 | 平面几何/stride 未校验 | plane 小于 band、stride<row_bytes | **部分加固**：stride `.max(row_bytes)` 防零/负；宿主标准几何一致，矩阵未触发越界 |
| 高 | 硬编码 color 双平面描述符 | 单色/1200dpi 空白带→0 输出→824 | **已修复**：统一单 24bpp contone 模板（首 u32=2、code `0x12`），全模式获 ACTIVE 光栅（文首） |
| 高 | 彩色被渲染为单色 / 双平面挂起 / 光栅图像黑块 | `cb_query_color` 忽略 kind 恒回 `plane_count=1`；或广告双平面模板使宿主把图像半色调为 1-bit K | **已修复**：id=5 统一单 contone 模板，宿主对所有内容送 ACTIVE RGB contone；灰度在 OCM 内亮度化；双平面中间方案已废弃（文首"PDF 图像黑块修复"） |
| 高 | DPI 误声明 600 | 1200dpi 放大 2× | **已修复**：Query `+0x08`→`request_dpi` |
| 高 | 硬编码 A4 纸张命令 | Legal 14" 被 A4 页长裁切 | **已修复**：PageDesc 主尺寸动态查表 `ESC&l#A` |
| 中 | trace 参数急切求值 | 生产热路径死堆分配 + `+0x110` 容量校验前越界读 | **已修复**：`trace_log!` 宏整体编译消除；`cb_size` 校验前置 |
| 中 | ctx 无魔数/双重释放 | deinit 后回调、重复 deinit | **剩余（PLAUSIBLE）**：宿主单次 deinit、标准生命周期未触发；建议 ctx 魔数 + 幂等 deinit |
| 中 | 向宿主结构越界写 | cb 表/OutputDesc 尺寸假设 | **已核对**：仅写文档化 `CB_OFF_*`（0x148 表）/0x170/0x150 槽，`write_bytes` 按结构体尺寸 |
| 中 | 并发回调数据竞争 | cancel 线程与 send_band 并发 | **剩余（PLAUSIBLE）**：宿主单线程送带契约，矩阵未触发；建议每引擎 Mutex |
| 中 | 超大尺寸分配 abort | w/h 接近 i32::MAX | **剩余**：64 位下 A4@1200 `w*h*3`≈10.7M 无溢出；建议显式尺寸上限 |
| 低 | 全局 write-fn 跨作业残留 | 多管线/直接 ImoInitialize | **剩余**：引擎构造时捕获自有 write_fn 副本；顺序单管线下安全 |

**模式边界（2026-12-10 最终）**：`cb_query id=5` 对彩色与灰度作业统一回复**单 24bpp contone** 模板（首 u32=2、code `0x12`），宿主对所有内容（含光栅/PDF 图像）送 ACTIVE RGB contone；`send_band_contone` 直接输出原版 `g12W` 单 24bpp contone，灰度作业在 OCM 内亮度灰度化，输出 `colored=0`。双平面模板（首 u32=6、code `0x16`）与双份 memcmp 中间方案已废弃。全矩阵 24/24 通过（文首）。宿主 `SendBand` 受 `devOCM+0x1a0` 模式门控（mode==2 走备用委托），`BandProc(+0x100)`/`BandProcEx(+0x140)` 为独立编码路径——Rust `cb_band_proc` 回单平面描述符、`cb_band_proc_ex` 回 `-10`（宿主容忍并回退 `SendBand`），普通打印不走这些路径。纯 K-only CM9 路径（`send_band_mono`）仍保留，当前灰度走单 contone 亮度化。

---

## 8. 目录结构与复现

- `original_driver/hpygid31_v4.inf_amd64_f2dde855107a5815/`：本机原版完整备份（gitignore，不分发）。
- `analysis/`：PE64 RTTI/优化画像、`gcc -O0` 基线、优化打包脚本、宿主/OCM 反汇编（disasm dump gitignore）。
- `hp1200_rust_driver/`：零依赖 Cargo Workspace（`hp1200-core`/`hp1200-dll`/`hp1200-ocm`/`hp1200-cli`）。
- `scripts/`：覆盖安装/还原/试印/并存签名/轮询/崩溃转储脚本。
- `optimized_driver/`：编译产物与优化资源包（gitignore，二进制经 Releases 发布）。

```powershell
cd hp1200_rust_driver
cargo test --workspace                 # CM9/CM10 位级精确、PCL3GUI/PCLmS 往返解码、OCM 全生命周期
cargo build --release --workspace
.\target\release\hp1200_opt.exe bench
.\target\release\hp1200_opt.exe compare-dll
# 完整 OCM 覆盖安装（管理员）
cargo build --release -p hp1200-ocm
Copy-Item target\release\hpygiddrv31_rs.dll ..\optimized_driver\hp1200_turbo_v4\amd64\hpygiddrv31.dll -Force
..\scripts\install_complete_ocm_overwrite.ps1
..\scripts\test_turbo_queue.ps1 -QueueName "HP DeskJet 1200 series" -OutFile "$env:TEMP\verify.pcl3"
```

> 出于版权合规与仓库体积，`.gitignore` 排除原版专有二进制、备份、日志、编译产物与本地 disasm dump。任何人可在自己的 Windows 电脑从本地 DriverStore 提取原版驱动，完整复现全部反汇编、对比与覆盖安装实验。