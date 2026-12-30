# 内置连接工具

本目录随 RealConnect 安装包一起分发，使用未经修改的 scrcpy 4.0 官方 Windows x64 运行文件。

- 官方发布：<https://github.com/Genymobile/scrcpy/releases/tag/v4.0>
- 下载地址：<https://github.com/Genymobile/scrcpy/releases/download/v4.0/scrcpy-win64-v4.0.zip>
- 官方压缩包 SHA-256：`75dbeb5b00e6f64292f26f70900ae55ca397786bdfb0b9bbeb481a0549047457`

包含 `adb.exe`、`scrcpy.exe`、`scrcpy-server`、8 个配套 DLL 和 2 个图标，约 40 MiB。不包含批处理或 VBS 启动脚本。更新时应从同一个官方版本中整体替换运行文件，确保客户端、服务端与 DLL 匹配。

Tauri 通过 `bundle.resources` 将目录复制到安装目录中的 `resources/scrcpy/`，Rust 使用 `app.path().resource_dir()` 定位，因此不依赖工作目录或开发机器的绝对路径。首次启动和自动探测优先选择此处；已有有效的自定义路径会保留。

## 来源与许可

组件版本依据 scrcpy v4.0 的 [依赖构建脚本](https://github.com/Genymobile/scrcpy/tree/v4.0/app/deps)。原始许可文本保存在 `licenses/` 中，并随工具一起打包。

| 组件 | 版本 | 许可文件 | 对应源代码 |
|---|---|---|---|
| scrcpy 客户端与服务端 | 4.0 | [Apache 2.0](licenses/scrcpy-Apache-2.0.txt) | <https://github.com/Genymobile/scrcpy/tree/v4.0> |
| Android Platform Tools（ADB） | 37.0.0 | [原始 NOTICE](licenses/ADB-NOTICE.txt) | <https://android.googlesource.com/platform/packages/modules/adb/> |
| FFmpeg | 8.1.1 | [LGPL 2.1](licenses/FFmpeg-LGPL-2.1.txt) | <https://ffmpeg.org/releases/ffmpeg-8.1.1.tar.xz> |
| SDL | 3.4.8 | [zlib](licenses/SDL-zlib.txt) | <https://github.com/libsdl-org/SDL/tree/release-3.4.8> |
| libusb | 1.0.29 | [LGPL 2.1](licenses/libusb-LGPL-2.1.txt) | <https://github.com/libusb/libusb/tree/v1.0.29> |
| dav1d（FFmpeg 的依赖） | 1.5.3 | [BSD 2-Clause](licenses/dav1d-BSD-2-Clause.txt) | <https://code.videolan.org/videolan/dav1d/-/tree/1.5.3> |

ADB 的 NOTICE 提取自 Google 官方 `platform-tools_r37.0.0-win.zip`，该压缩包 SHA-256 为 `4fe305812db074cea32903a489d061eb4454cbc90a49e8fea677f4b7af764918`，与 scrcpy 上游依赖脚本记录一致。
