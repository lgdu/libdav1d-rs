# AV1 解码对照测试

在同一台 Linux 主机上把 [driver.c](driver.c) 分别链接到 AOSP 的 C 库和本项目的 Rust 静态库。两边读取相同的 AV1 IVF 文件，使用相同的 C API。先核对解码结果，再测量时间和峰值常驻内存。

## 复现单线程测试

需要 Rust、C 编译器、Git、Meson、Ninja、Python 3.9+、带 libaom-av1 的 FFmpeg 和可读取的 `/proc/self/status`。x86 汇编版本还需要 NASM。请在仓库根目录运行。

```sh
cargo build --locked --release --lib
bash bench/build-aosp.sh
python3 bench/run.py --generate-only
python3 bench/run.py --include target/aosp-src/include \
  --ref-lib target/aosp-asm/src/libdav1d.a --ref-label aosp-asm \
  --threads 1 --delay 1 --runs 5 --json target/bench/asm.json
```

[build-aosp.sh](build-aosp.sh) 固定 AOSP 源码版本，用 Meson 在主机上编译启用和禁用手写汇编的两份静态库。要对照禁用汇编的 C 版，请将最后一条命令中的 `aosp-asm` 换成 `aosp-scalar`，并单独保存报告。比较时注明双方是否启用了汇编。主机测试不能代替 Android 真机实测。

已有系统版 `libdav1d.so.7` 和匹配的开发头文件时，省略 `--include`、`--ref-lib` 和 `--ref-label` 即可对照系统库。其他 Rust 构建可以用 `--rust-lib PATH` 指定。若要衡量相对上游 rav1d 的改动，可改用 `--ref-lib /path/to/upstream/librav1d.a --ref-label upstream-rav1d`，确保构建选项相同，并将结果与 AOSP 基线分开报告。脚本只编译驱动，每次更改解码器都需要先重新构建静态库。

## 片源和校验

`--generate-only` 在 `target/bench/` 中生成下列视频。`--generate` 会重新生成并立即运行。省略输入路径时复用这三份文件。生成器使用 FFmpeg 的 `testsrc2` 和 libaom-av1，30 fps，CRF 32，GOP 上限 32 帧。编码速度和内容可能受 FFmpeg 与 libaom 版本影响，请按 JSON 中的输入 SHA-256 确认片源。

| 尺寸 | 像素格式 | 预期输出帧数 |
| --- | --- | ---: |
| 640 × 360 | yuv420p | 120 |
| 1280 × 720 | yuv420p10le | 90 |
| 1920 × 1080 | yuv420p | 60 |

也可在命令末尾传入一个或多个自己的 `.ivf` 文件。自选片源的预期帧数取自参考库的实际输出。只接受 AV01、32 字节 IVF 文件头、1 字节至 256 MiB 的包和不超过 8192 × 8192 个像素的帧。

每个片源先各解码一次，逐字节比较 Y、U、V 的可见样本，忽略行尾填充，单色只比较 Y。10/12 位样本按本机字节序写为 16 位。数据流结束后取完全部延迟帧。解码失败、零帧、帧数或原始字节不一致均返回非零状态。校验阶段会在 `target/bench/` 暂存两份未压缩输出，三个预设中最大约需 475 MiB 可用空间。仅校验用 `--check-only`。每次解码默认超时 300 秒，超时后脚本终止该驱动进程并报错。长视频可用 `--timeout 秒数` 调整。

## 性能口径

- 两边默认单线程解码，设置 `n_threads=1`、`max_frame_delay=1`。报告包含实际帧延迟。多线程可用 `--threads 4 --delay 2`，自动配置可用 `--threads 0 --delay 0`。单独覆盖 Rust 参数用 `--rust-threads` 或 `--rust-delay`，报告此类结果时须说明参数差异。保留默认胶片颗粒、全部环路滤波和所有帧类型。
- 默认沿用当前进程的 CPU 亲和性。运行 `grep Cpus_allowed_list /proc/self/status` 查看允许的逻辑 CPU 编号。可在测试命令中加 `--cpu N`，将 Python 脚本及两边的子进程固定在同一个逻辑 CPU 上。若指定的编号不可用或绑定失败，脚本会退出并报错。JSON 的 `cpu_affinity` 记录实际绑定范围。
- 校验阶段不计入统计。每轮为双方各启动一个独立进程，每轮轮换先后顺序。进程内使用 `CLOCK_MONOTONIC` 从 `dav1d_open` 前计到 `dav1d_close` 后，包括读取 IVF、分包、解码、取帧、释放和排空，不写 YUV。每轮都复查输出帧数。另用 `CLOCK_PROCESS_CPUTIME_ID` 记录进程 CPU 时间 `cpu_ns`，用于诊断调度干扰。多线程时这一数值是所有线程的累计时间，达标判断始终使用墙钟耗时。
- 峰值为驱动进程的 Linux `VmHWM`，单位 KiB，包括解码库、驱动及工作线程，排除 Python 启动器和文件缓存。该内核数字是估计值。建议在系统空闲时多次复测并记录 CPU、可用核数、容器配额与编译选项。
- 每个片源分别取两边墙钟耗时和峰值 RSS 的中位数，降幅为 `100 × (参考库 − Rust) / 参考库`。负值表示 Rust 消耗更多。每个片源均需满足耗时降低至少 50% 且峰值 RSS 降低至少 30%。`--enforce` 使任一未达标的测试返回非零状态，保留原始 JSON。
- `--build-only` 只生成 `target/bench/ref` 和 `target/bench/rust`。后续可加 `--skip-build` 复用这两个可执行文件，确保它们对应所需版本。可单独运行 `target/bench/rust FILE.ivf 1 1 --raw > out.yuv`，去掉 `--raw` 即为计时模式。统计 JSON 写入标准错误。

## 扩展对照和编译优化

以下步骤依赖 GitHub 上的 rav1d 源码和随仓库提供的 dav1d-test-data。Rust 版和上游均用 rustc 1.94.0 构建。PGO（Profile-Guided Optimization）先记录一组训练片源中的分支与调用频率，再让 LLVM 按频率重新优化解码器。请用与评测集分离的训练片源，并在目标主机上重新生成性能数据。

```sh
git init target/upstream
git -C target/upstream fetch --depth=1 https://github.com/memorysafety/rav1d.git 570ea3be127c0ab01793c4da04ec409e56333ba6
git -C target/upstream checkout --detach FETCH_HEAD
cargo build --manifest-path target/upstream/Cargo.toml -p rav1d --lib --release --locked
data=target/upstream/tests/dav1d-test-data
rustup component add llvm-tools-preview
bash bench/pgo.sh "$data"/8-bit/vq_suite/*.ivf "$data"/10-bit/data/*.ivf

python3 bench/run.py --include target/aosp-src/include \
  --ref-lib target/aosp-asm/src/libdav1d.a --ref-label aosp-asm \
  --extra upstream=target/upstream/target/release/librav1d.a \
  --extra pgo=target/pgo/release/librav1d.a \
  --threads 1 --delay 1 --cpu 2 --runs 12 --json target/bench/single.json \
  target/bench/640x360-yuv420p.ivf target/bench/1280x720-yuv420p10le.ivf \
  target/bench/1920x1080-yuv420p.ivf "$data"/8-bit/sframe/autostitch-480p-240p-160p-10s.ivf
```

按需替换 CPU 编号。初测还加入了 `--extra scalar=target/aosp-scalar/src/libdav1d.a` 并使用 `--runs 5`。`--extra 名称=静态库路径` 让其他版本参与相同的逐字节校验和轮换计时，采用参考组线程设置。JSON 的 `median` 和 `runs` 包含所有版本。`passed`、`reduction_pct` 及 `--enforce` 针对 `rust` 和 `ref` 两组，评估 PGO 达标情况时可把 `--extra pgo=...` 改为 `--rust-lib target/pgo/release/librav1d.a`。

## 完整 IVF 样本校验

先按上面的说明准备测试数据。用同一套头文件编译 C、Rust 两个驱动，执行单线程对照。脚本对比所有非 oss-fuzz 目录下的 IVF 样本，按样本比对显示帧总数和可见平面字节流的 SHA-256。此步骤只检查正确性，散列和进程通信不计入性能报告。

```sh
python3 bench/run.py --build-only --include target/aosp-src/include \
  --ref-lib target/aosp-asm/src/libdav1d.a
python3 bench/check-corpus.py target/upstream/tests/dav1d-test-data --threads 1 --delay 1
```

## 只判断单线程速度

`speed.py` 从上面生成的原始报告中读取各轮实测值。它要求两方均使用单线程和 1 帧延迟，先取各片源的墙钟时间中位数，再相加。正的降幅表示候选版本用时更少。此分析不使用内存指标，`run.py` 里原有的双目标准入检查保持独立。

```sh
python3 bench/speed.py target/bench/single.json
python3 bench/speed.py target/bench/single.json --candidate pgo --enforce
```

`--reference` 和 `--candidate` 取报告中的版本名。脚本在每个片源内按轮次成对重采样 5,000 次，输出总耗时降幅的 95% 百分位区间，随机种子固定为 1。区间下界大于 0 时 `faster_on_suite` 才为真。使用 `--enforce` 时，如果没有满足这个条件则退出码为 1。区间仅反映这些片源与测量轮次的变化，主机负载持续变化、调频、片源选择和设备差异仍可能影响结论。每个片源的 `wins` 表示同轮耗时较短的次数。

对于 Android 真机，可用 `python3 bench/speed.py --android 360.json 720.json 1080.json --enforce` 汇总同一设备、同一套二进制的多份报告。生成命令见 [Android 单线程测试](../android/README.md#单独判断单线程速度)。

## 360p 与单线程耗时目标

[本轮报告](SMALL.md)沿用原有四段视频和 AOSP 汇编基线。每个版本单线程、单帧延迟，保留所有滤波。两批原始墙钟数据合并后共 64 轮。另用两段 360p 视频做 40 轮独立复测，不改变主测试中 360p 的权重。

```sh
python3 bench/speed.py bench/small-compare.json --append bench/small-paired.json \
  --min-reduction-pct 15
python3 bench/speed.py bench/small-360.json --reference previous
```

指定 `--min-reduction-pct 15` 会额外报告估计降幅是否超过 15%（`point_estimate_above_target`），以及 95% 区间下限是否也超过 15%（`lower_bound_above_target`）。加上 `--enforce` 时，只有下限严格超过指定值才返回成功。省略目标时仍只判断下限是否高于零。`run.py` 末尾的 `MISS` 沿用早期的速度和内存双目标，本轮只看 `speed.py`。

按上文准备 AOSP、FFmpeg 测试片源、上游测试集和 llvm-tools-preview。在仓库根目录用 Bash 运行以下命令。PGO 用 464 个独立片源训练，只参与主测试的第一批。补测的 `frames_refs_short_signaling.ivf` 属于训练目录，补测只比较未使用 PGO 的版本。另用 32 轮只对照本版和上版 Rust，在这份报告中 `ref` 代表上版 Rust。

```sh
git worktree add --detach target/before-small 4dee0cd89a7cbf4f07e0352ab0564ef8ed3d3f13
cargo build --locked --release --lib --manifest-path target/before-small/Cargo.toml
cargo build --locked --release --lib
data=target/upstream/tests/dav1d-test-data
bash bench/pgo.sh "$data"/8-bit/{data,vq_suite,resize,features,mv,mfmv,svc}/*.ivf \
  "$data"/10-bit/data/*.ivf
samples=(target/bench/640x360-yuv420p.ivf target/bench/1280x720-yuv420p10le.ivf
         target/bench/1920x1080-yuv420p.ivf "$data"/8-bit/sframe/autostitch-480p-240p-160p-10s.ivf)
core=$(python3 bench/pick-cpu.py --rounds 3 2>target/bench/small-cpu.json)
common=(--include target/aosp-src/include --ref-lib target/aosp-asm/src/libdav1d.a
        --ref-label aosp-asm --threads 1 --delay 1 --cpu "$core")
old=target/before-small/target/release/librav1d.a
python3 bench/run.py "${common[@]}" --runs 16 --extra previous="$old" \
  --extra pgo=target/pgo/release/librav1d.a \
  --json target/bench/small-compare.json "${samples[@]}"
python3 bench/run.py "${common[@]}" --runs 48 \
  --json target/bench/small-paired.json "${samples[@]}"
python3 bench/run.py "${common[@]}" --runs 40 --extra previous="$old" \
  --json target/bench/small-360.json "${samples[0]}" \
  "$data"/8-bit/features/frames_refs_short_signaling.ivf
python3 bench/run.py --include target/aosp-src/include --ref-lib "$old" \
  --ref-label previous-4dee0cd --threads 1 --delay 1 --cpu "$core" --runs 32 \
  --json target/bench/small-previous.json "${samples[@]}"
python3 bench/speed.py target/bench/small-previous.json
python3 bench/speed.py target/bench/small-compare.json \
  --append target/bench/small-paired.json --min-reduction-pct 15 --enforce
```

仓库内的 [obmc.ivf](../tests/fixtures/obmc.ivf) 覆盖 4:2:0 重叠块运动补偿和拆分色度预测，[tiny444.ivf](../tests/fixtures/tiny444.ivf) 覆盖 133×97 的 4:4:4 小块。运行 `cargo test --locked --test block_rows` 核对单线程与多线程的输出。追加 `--no-default-features --features bitdepth_8,bitdepth_16` 也能检查纯 Rust 路径。

## 动态分辨率与小块运动补偿

[上轮结果](MC.md)比较默认 release、上版 Rust、可选的 PGO 构建与开启汇编的 AOSP。按上文准备 AOSP、FFmpeg 测试片源、上游测试集和 llvm-tools-preview。切换到本轮报告对应的仓库版本，在根目录用 Bash 运行。PGO 仅用于对照，训练使用 464 个其他视频，排除整个 `sframe` 目录和四段计时片源。训练和最终编译期间保持源码、工具链和编译选项一致。

```sh
git worktree add --detach target/before-mc 97d21e8ed78be7d1e2760b49795644e1a10ee4ed
cargo build --release --locked --lib --manifest-path target/before-mc/Cargo.toml
cargo build --release --locked --lib
data=target/upstream/tests/dav1d-test-data
bash bench/pgo.sh "$data"/8-bit/{data,vq_suite,resize,features,mv,mfmv,svc}/*.ivf \
  "$data"/10-bit/data/*.ivf
samples=(target/bench/640x360-yuv420p.ivf target/bench/1280x720-yuv420p10le.ivf
         target/bench/1920x1080-yuv420p.ivf "$data"/8-bit/sframe/autostitch-480p-240p-160p-10s.ivf)
core=$(python3 bench/pick-cpu.py --rounds 3 2>target/bench/mc-cpu.json)
common=(--include target/aosp-src/include --ref-lib target/aosp-asm/src/libdav1d.a
        --ref-label aosp-asm --threads 1 --delay 1 --cpu "$core")
old=target/before-mc/target/release/librav1d.a
python3 bench/run.py "${common[@]}" --resolution-timing --runs 12 --extra previous="$old" \
  --json target/bench/mc-resolution.json "${samples[3]}" tests/fixtures/resized.ivf
python3 bench/run.py "${common[@]}" --runs 12 --extra previous="$old" \
  --extra pgo=target/pgo/release/librav1d.a \
  --json target/bench/mc-compare.json "${samples[@]}"
python3 bench/run.py "${common[@]}" --runs 32 \
  --json target/bench/mc-paired.json "${samples[@]}"
python3 bench/speed.py target/bench/mc-compare.json --reference previous
python3 bench/speed.py target/bench/mc-compare.json --candidate pgo
python3 bench/speed.py target/bench/mc-compare.json --append target/bench/mc-paired.json --enforce
```

`--resolution-timing` 只用于定位耗时。编译时开启此选项后，驱动每取得一个显示帧就读取一次时钟。第一段从打开解码器前开始，后续每段从上一显示帧取出时开始。按本帧与上一帧可见宽高是否相同，分别累加到 `steady_ns` 和 `change_ns`，第一段单记为 `first_ns`。间隔可包含读包、未显示帧和上一帧的释放。分辨率不变时也可能引用其他尺寸的帧。最后一帧之后的释放、排空和关闭只计入 `wall_ns`。每一项独立取中位数。带额外计时的测试与正式对照分开运行。

不下载外部测试集也可以运行 `cargo test --locked --test block_rows`。其中的 [resized.ivf](../tests/fixtures/resized.ivf) 是用 libaom 3.12.1 随机调整分辨率生成的 12 帧小样本，[测试源码](../tests/block_rows.rs)记录了生成参数、各帧尺寸和 AOSP 输出校验值。

## 上一轮单次解码路径对照

本节对应 [上一轮报告](SPEED.md)。请在 `97d21e8` 的工作树按前文准备 AOSP 库、测试片源和上游测试集。以下命令以 Linux x86_64 和 Bash 为例。上一版 `previous`、合入单次解码专用路径之前的 `baseline` 和当前版 `rust` 都用 Cargo release 默认选项。已创建过工作树时跳过相应创建命令，并核对提交。

```sh
git worktree add --detach target/previous fe6b92717b912b5704e49ae3403b87293cd79e57
git worktree add --detach target/translation fe806194d3273f11d31d7a7b3045a11712820b13
cargo build --locked --release --lib --manifest-path target/previous/Cargo.toml
cargo build --locked --release --lib --manifest-path target/translation/Cargo.toml
cargo build --locked --release --lib
data=target/upstream/tests/dav1d-test-data
samples=(target/bench/640x360-yuv420p.ivf target/bench/1280x720-yuv420p10le.ivf
         target/bench/1920x1080-yuv420p.ivf "$data"/8-bit/sframe/autostitch-480p-240p-160p-10s.ivf)
core=$(python3 bench/pick-cpu.py 2>target/bench/cpu-selection.json)
common=(--include target/aosp-src/include --ref-lib target/aosp-asm/src/libdav1d.a
        --ref-label aosp-asm --threads 1 --delay 1 --cpu "$core")
python3 bench/run.py "${common[@]}" --runs 16 \
  --extra previous=target/previous/target/release/librav1d.a \
  --extra baseline=target/translation/target/release/librav1d.a \
  --json target/bench/speed-single-pass.json "${samples[@]}"
python3 bench/speed.py target/bench/speed-single-pass.json
python3 bench/speed.py target/bench/speed-single-pass.json --reference previous
python3 bench/speed.py target/bench/speed-single-pass.json --reference baseline
python3 bench/run.py "${common[@]}" --runs 24 --json target/bench/speed-paired.json "${samples[@]}"
python3 bench/speed.py target/bench/speed-single-pass.json --append target/bench/speed-paired.json
```

追加的 24 轮只运行本版与原版。用 `--append` 合并时会检查系统标识、CPU 亲和性、两端驱动二进制的 SHA-256、线程设置、输入、输出和每组轮数。请确保两次测试在同一台机器上进行。合并的是各轮原始耗时，再对 40 轮取中位数。

请等所有构建和其他负载结束后再选核。也可直接指定一个固定的 CPU 编号。默认的选核脚本用独立于视频的 SHA-256 负载依次测量所有可用逻辑 CPU，每个 CPU 测三次，每次一秒，选择 Linux `/proc/stat` 中等待宿主机的时间占比最低者。整个测试中所有版本都在同一逻辑 CPU 运行。绑核时，原始报告的 `cpu_steal_ns` 记录启动子进程前后该计数器的差值。其粒度取决于系统，统计范围也比进程内的计时区间稍大。只用它观察调度干扰，不从耗时中扣除。

## 中间版本的复测

[20 轮对照](speed-translation.json)在 `fe80619` 上额外测试了针对本机 CPU 的 PGO 构建。训练和使用配置时都为解码器启用 `-Ctarget-cpu=native`，只适合指令集与构建主机兼容的机器。先安装前文的 LLVM 工具。下面沿用上一节的工作树和数组。当前版与这次对照都使用[同一个选核结果](cpu-selection.json)。

```sh
(
  cp bench/pgo.sh target/translation/target/pgo-native.sh
  cd target/translation
  data=../upstream/tests/dav1d-test-data
  PGO_NATIVE=1 bash target/pgo-native.sh "$data"/8-bit/vq_suite/*.ivf "$data"/10-bit/data/*.ivf
)
python3 bench/run.py "${common[@]}" --runs 20 \
  --rust-lib target/translation/target/release/librav1d.a \
  --extra previous=target/previous/target/release/librav1d.a \
  --extra pgo=target/translation/target/pgo/release/librav1d.a \
  --json target/bench/speed-translation.json "${samples[@]}"
python3 bench/speed.py target/bench/speed-translation.json --candidate pgo
```

[10 轮初测](speed-round2.json)和[18 轮复测](speed-confirm.json)针对 `c72a6fb`。此时还没有平移预测快速路径和 AVX2 直接平均。10 轮初测未记录 `cpu_steal_ns`。以下命令沿用上一节的测试文件、工作树和 `samples` 数组，在独立工作树生成中间版的三个静态库。PGO 使用可移植的编译选项，另一个 native 组不使用 PGO。

```sh
git worktree add --detach target/intermediate c72a6fb
(
  cd target/intermediate
  cargo rustc --locked --release --lib --crate-type staticlib -- -Ctarget-cpu=native
  cp target/release/librav1d.a target/native.a
  cargo build --locked --release --lib
  data=../upstream/tests/dav1d-test-data
  bash bench/pgo.sh "$data"/8-bit/vq_suite/*.ivf "$data"/10-bit/data/*.ivf
)
libs=target/intermediate/target
common=(--include target/aosp-src/include --ref-lib target/aosp-asm/src/libdav1d.a
        --rust-lib "$libs"/release/librav1d.a --ref-label aosp-asm --threads 1 --delay 1 --cpu 2)
python3 bench/run.py "${common[@]}" --runs 10 \
  --extra previous=target/previous/target/release/librav1d.a \
  --extra pgo="$libs"/pgo/release/librav1d.a --extra native="$libs"/native.a \
  --json target/bench/speed-round2.json "${samples[@]}"
python3 bench/run.py "${common[@]}" --runs 18 \
  --extra pgo="$libs"/pgo/release/librav1d.a \
  --json target/bench/speed-confirm.json "${samples[@]}"
```
