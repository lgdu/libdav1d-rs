# libdav1d-rs

面向单线程软件解码的 AV1 库。基于 [Prossimo rav1d](https://github.com/memorysafety/rav1d/tree/570ea3be127c0ab01793c4da04ec409e56333ba6) 开发，保留 Rust 解码核心、x86/ARM 汇编和 dav1d 7.0.0 C 接口，构建时无需 C 版 libdav1d。Cargo 包名和 Rust 导入名沿用 `rav1d`，便于从上游迁移。

[单线程性能实测](bench/SPEED.md) · [复现步骤](bench/README.md) · [Android 构建](android/README.md) · [来源与许可](NOTICE.md)

本轮在 Linux x86_64 固定单核，使用相同的 C 驱动和启用汇编的 AOSP libdav1d 对照。四段视频共 570 帧，合并 40 轮后，Rust release 各段耗时中位数合计为 1,953.47 毫秒，原版为 1,917.40 毫秒。Rust 在 720p 10 位和 1080p 8 位上分别少用 4.7% 和 10.0% 时间，四段合计多用 1.9%，尚未实现稳定领先。763 个测试码流均与原版输出一致。Android 已交叉编译，真机速度待测。本轮仅优化速度，[上一轮报告](bench/RESULTS.md)保留内存对照。

## 快速开始

在 Linux x86_64 上安装 Rust、C 工具链和 NASM，推荐用 rustup 安装稳定版 Rust。以 release 模式运行性能测试。

```sh
cargo build --locked --release --lib
cargo test --locked
cargo run --locked --release --example decode_ivf -- input.ivf > output.yuv
```

[示例](examples/decode_ivf.rs) 使用单线程，支持 AV1 IVF 文件或标准输入，输出去掉行尾填充的平面 YUV。8 位每个样本 1 字节，10/12 位每个样本用本机字节序的 16 位整数。单色画面只有 Y 平面。MP4、WebM 等容器需要先解封装。

## Rust 接口

```rust
use rav1d::{Decoder, Picture, PlanarImageComponent, Rav1dResult, Settings};

fn decode(packets: impl Iterator<Item = (i64, Box<[u8]>)>) -> Rav1dResult {
    let mut decoder = Decoder::with_settings(&Settings::single_threaded())?;
    let mut output = |picture: Picture| -> Rav1dResult {
        for row in picture.plane_rows(PlanarImageComponent::Y) {
            // row 直接借用当前画面的可见亮度数据。
            std::hint::black_box(row);
        }
        Ok(())
    };
    for (pts, packet) in packets {
        decoder.decode_packet(packet, Some(pts), &mut output)?;
    }
    decoder.finish(output)
}
```

`decode_packet` 接收已解封装的 AV1 数据，处理解码器暂时无法接收数据的情况，按显示顺序交付画面。流结束时调用 `finish` 取完剩余画面。跳转到新关键帧前可用 `flush` 丢弃旧状态。持续持有 `Picture` 会占用画面缓冲区，处理完成后应及时释放。`Settings::new()` 保留上游的自动线程选择。

## C 接口

使用 [AOSP 对应的头文件](src/include/dav1d) 和 `target/release/librav1d.a`。应用程序中只链接一个提供 `dav1d_*` 符号的解码库。

```c
#include <dav1d/dav1d.h>

int open_decoder(Dav1dContext **ctx) {
    Dav1dSettings s;
    dav1d_default_settings(&s);
    s.n_threads = 1;
    s.max_frame_delay = 1;
    return dav1d_open(ctx, &s);
}
```

在 Linux 上验证 C 头文件、数据释放回调和画面生命周期。

```sh
cc -std=c11 -O3 -Isrc/include tests/abi.c target/release/librav1d.a \
    -pthread -ldl -lm -o target/test-abi
target/test-abi
```

[完整 C 示例](bench/driver.c) 包含送包、取帧和排空流程。默认保留所有帧、环路滤波和胶片颗粒。可用 `--no-default-features --features bitdepth_8,bitdepth_16` 测试无手写汇编的 Rust 路径。
