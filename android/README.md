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
