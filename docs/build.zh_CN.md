# 源码编译

[返回快速开始](../README.zh_CN.md) · [English](build.md)

安装 [Rust 工具链](https://www.rust-lang.org/tools/install)、Git 和[运行依赖](dependencies.zh_CN.md)，再克隆并编译：

```bash
git clone https://github.com/Detteee/bilistream.git
cd bilistream
cargo build --locked --release --bin bilistream
./target/release/bilistream
```

Windows 请改为运行 `target\release\bilistream.exe`。打开 `http://localhost:3150`，按[首次设置说明](first-run.md)操作。

## TLS 编译要求

HTTP 和 WebSocket 客户端统一使用 rustls 的 AWS-LC provider。源码编译需要
C/C++ 编译器；标准 Linux 构建编译依赖自带的 AWS-LC 源码，不依赖系统 OpenSSL。
Windows x86/x64 的汇编编译使用 NASM；目标平台或 AWS-LC 配置要求时还需安装 CMake。

默认 TLS 1.3 配置优先使用 X25519 + ML-KEM-768 混合密钥交换，同时保留经典密钥交换
和 TLS 1.2 以连接现有上游。服务器支持时才能协商出后量子密钥交换；该 provider
不会改变单独安装的 yt-dlp、streamlink 或 FFmpeg 的 TLS 配置。

## Web UI 资源

仓库已包含编译好的 Web UI。修改 `webui/src` 或 `webui/public-src` 后，先用 Node.js 22+ 重新生成，再编译 Rust：

```bash
npm ci --prefix webui --ignore-scripts
npm --prefix webui run build
```

## 可选桌面应用

可选桌面包位于 `src-tauri`（`bilistream-tauri`），共用 Rust 后端，需要 [Tauri 平台依赖](https://v2.tauri.app/start/prerequisites/)。

## Linux 交叉编译

安装 [cargo-zigbuild](https://github.com/rust-cross/cargo-zigbuild) 和 [Zig](https://ziglang.org/download/) 后，可用以下命令进行 Linux 交叉编译：

```bash
cargo zigbuild --locked --target x86_64-unknown-linux-gnu.2.36 --release
```
