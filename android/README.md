# Android NDK

在 x86_64 Linux 上使用 NDK r28c、Rust 1.94 和 API 29 交叉编译。ARM64 启用 NEON 和上游运行时 CPU 特性检测。x86_64 使用 NASM。Rust 目标和 NDK 安装在本机即可，无需 AOSP 完整源码树。

```sh
rustup target add aarch64-linux-android x86_64-linux-android
export ANDROID_NDK_HOME="$HOME/Android/Sdk/ndk/28.2.13676358"
bash android/build.sh
# 只构建 ARM64 可用 bash android/build.sh arm64-v8a
```

`target/android/<ABI>/` 生成 `librav1d.a`、`librav1d.so` 和 `decode-ivf`。共享库只导出头文件声明的 19 个 dav1d API 符号。公开头文件位于 `target/android/include/dav1d/`。在 AOSP 或 NDK 项目中启用新库时，避免同时链接原版 libdav1d。代码没有修改系统镜像，也没有自动替换 Android 的媒体组件。

## 在测试设备验证

将 ABI 改为设备对应值，使用同一文件验证解码和性能。单线程参数依次为线程数和最大帧延迟。工具输出的计时单位是 ns，峰值 RSS 单位是 KiB。

```sh
abi=arm64-v8a
adb shell mkdir -p /data/local/tmp/rav1d
adb push target/android/$abi/librav1d.so target/android/$abi/decode-ivf input.ivf /data/local/tmp/rav1d/
adb shell 'cd /data/local/tmp/rav1d && chmod +x decode-ivf && LD_LIBRARY_PATH=. ./decode-ivf input.ivf 1 1'
adb exec-out 'cd /data/local/tmp/rav1d && LD_LIBRARY_PATH=. ./decode-ivf input.ivf 1 1 --raw 2>/dev/null' > device.yuv
```

用相同 NDK、ABI、API 等级和 [driver.c](../bench/driver.c) 链接 AOSP C 库，在相同设备、CPU 核心和温度条件下交替运行，并对照输出。Linux 主机数据不代表 Android 真机性能。

## ARM64 单线程对照

使用带有 ADB 的电脑和已授权的 Android 10 或以上 ARM64 测试机。源码构建时先完成前面的 Rust 编译，再准备 [AOSP 基线](../bench/build-aosp.sh)。下面的脚本用同一个 NDK、API 等级和驱动构建两个独立程序。C 版复用 AOSP 的 ARM64 配置和汇编，启用运行时特性检测。它是 NDK release 构建，未复现整套平台编译器与系统加固选项。

```sh
bash bench/build-aosp.sh
bash android/build-reference.sh
python3 android/compare.py input.ivf --runs 10 > android-result.json
```

解压预编译包后可在包内直接运行 `python3 compare.py input.ivf --bin arm64-v8a --runs 10 > android-result.json`。连接多台设备时请先设置 `ANDROID_SERIAL`。可通过 `adb shell 'grep Cpus_allowed_list /proc/self/status'` 查看可用核心，添加 `--cpu N` 让两个进程都通过 taskset 绑定到指定核心。保持散热和电源条件一致，记录核心类型。未指定时由系统调度。

脚本在设备的 `/data/local/tmp` 下新建临时目录，只推送两个程序、两个共享库和指定的 IVF。先在设备上核对画面数量与可见 YUV 的 SHA-256，再交替运行两个程序，最后清理此次上传的文件。计时不含 USB 传输、输出和散列。JSON 里的 `wall_ns` 是实际耗时，`cpu_ns` 是进程 CPU 时间，`peak_kib` 是峰值 RSS。降幅 `reduction_pct` 为正表示 Rust 用得更少。汇总 `passed` 只考虑实际耗时和峰值 RSS。

预编译包附带三个固定尺寸片源和一个 12 帧的动态分辨率回归样本。可用下面的命令在解压目录测试 1080p 样本。此包内的两个解码器均为普通 release 构建。

```sh
python3 compare.py samples/1920x1080-yuv420p.ivf --bin arm64-v8a --runs 10 > result.json
```

## 单独判断单线程速度

在同一台设备上用相同的 CPU 设置和同一套二进制文件，每个视频保存一份报告。例如，在解压后的测试包根目录执行以下命令。也可以把自己的动态分辨率视频加入列表。短小的 `resized.ivf` 适合验证解码，计时建议使用更长的片源。

```sh
for file in samples/640x360-yuv420p.ivf samples/1280x720-yuv420p10le.ivf samples/1920x1080-yuv420p.ivf
do
  python3 compare.py "$file" --bin arm64-v8a --runs 20 > "$file.json" || exit 1
done
python3 bench/speed.py --android samples/640x360-yuv420p.ivf.json \
  samples/1280x720-yuv420p10le.ivf.json samples/1920x1080-yuv420p.ivf.json --enforce
```

在源码仓库使用 `android/compare.py` 和 `--bin target/android/arm64-v8a`。脚本检查报告中的设备型号、绑定核心、解码设置、驱动和库的 SHA-256，拒绝重复的视频。型号相同的设备无法靠型号字段区分，请始终使用同一台设备。至少完成两轮才能计算区间。汇总时只看每段视频解码时间中位数的总和。降幅的 95% 区间下界大于零时，`faster_on_suite` 为真，`--enforce` 通过。原始报告的 `passed` 保留耗时和内存的双目标判断。
