# 来源与许可

- Rust 核心、构建脚本和汇编来自 [memorysafety/rav1d 570ea3be](https://github.com/memorysafety/rav1d/tree/570ea3be127c0ab01793c4da04ec409e56333ba6)，由 VideoLAN、dav1d、ISRG 及 rav1d 贡献者开发。保留 [BSD-2-Clause](COPYING)、[贡献者名单](THANKS.md) 和各文件中的版权声明。仓库只导入所需源码，未导入上游 C 解码器、CLI 和大型测试数据。
- 公开的 C 头文件来自 [AOSP platform/external/libdav1d 0069f16a](https://android.googlesource.com/platform/external/libdav1d/+/0069f16ab4233244b3a55eccb45fe6b7d3fad312/include/dav1d/)，对应 dav1d 1.5.0、API 7.0.0，各文件保留其 BSD 许可。基准对照库从该提交单独构建。
- Rust 接口源自 [rust-av/dav1d-rs](https://github.com/rust-av/dav1d-rs/tree/94b1deaa1e25bf29c77bb5cc8a08ddaf7663eede)，MIT 许可全文见下方及 src/rust_api.rs。
- 本分支新增的解码器改动与基准脚本采用 BSD-2-Clause。仓库中的小型回归样本由 FFmpeg 和 libaom 本地生成。构建的静态库和动态库还包含 Cargo.lock 中列出的依赖，分发时请一并遵守各依赖的许可。

MIT License

Copyright (c) 2018 Luca Barbato

Permission is hereby granted, free of charge, to any person obtaining a copy
of this software and associated documentation files (the "Software"), to deal
in the Software without restriction, including without limitation the rights
to use, copy, modify, merge, publish, distribute, sublicense, and/or sell
copies of the Software, and to permit persons to whom the Software is
furnished to do so, subject to the following conditions:

The above copyright notice and this permission notice shall be included in all
copies or substantial portions of the Software.

THE SOFTWARE IS PROVIDED "AS IS", WITHOUT WARRANTY OF ANY KIND, EXPRESS OR
IMPLIED, INCLUDING BUT NOT LIMITED TO THE WARRANTIES OF MERCHANTABILITY,
FITNESS FOR A PARTICULAR PURPOSE AND NONINFRINGEMENT. IN NO EVENT SHALL THE
AUTHORS OR COPYRIGHT HOLDERS BE LIABLE FOR ANY CLAIM, DAMAGES OR OTHER
LIABILITY, WHETHER IN AN ACTION OF CONTRACT, TORT OR OTHERWISE, ARISING FROM,
OUT OF OR IN CONNECTION WITH THE SOFTWARE OR THE USE OR OTHER DEALINGS IN THE
SOFTWARE.

## 本轮 SIMD 更新

x86 熵解码与 CDEF 方向判断的汇编来自 [VideoLAN dav1d](https://github.com/videolan/dav1d)，沿用源码中的 BSD-2-Clause 许可及版权声明。

- [9af5ae4](https://github.com/videolan/dav1d/commit/9af5ae4eb5204706c7f381ec62635237179f172e) 由 Timothy Herchen 优化 MSAC 更新概率表时的写回，涉及 src/x86/msac.asm。
- [f5e4faa](https://github.com/videolan/dav1d/commit/f5e4faac7430ec3889a03669dfcb89ee0b0a8751) 由 Timothy Herchen 与 Henrik Gramner 增加 AVX-512 CDEF 方向判断，涉及 src/x86/cdef_avx512.asm 和 src/x86/cdef16_avx512.asm。本项目在 Rust 中按 CPU 能力选择对应实现。
