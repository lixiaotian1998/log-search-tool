# 日志检索工具

在 Windows 上跨文件检索日志，直接查看普通文件和嵌套压缩包中的命中行。排查一次请求时，可以先在所有来源搜索 `ERROR`，再用请求的 trace ID 缩小结果范围，进入原文查看前后发生了什么。

## 下载与使用

从 [Releases](https://github.com/lixiaotian1998/log-search-tool/releases) 下载 Windows x64 版 EXE。运行环境需要 Microsoft Edge WebView2 Runtime。

1. 启动程序，选择或拖入日志文件、目录或压缩包。支持 ZIP、TAR、TGZ、TAR.GZ 和 GZ，包括嵌套归档。
2. 按 `Ctrl+Shift+F` 输入关键词或正则表达式，按回车开始检索。使用 `F3` 和 `Shift+F3` 在命中位置间前后跳转。
3. 检索完成后，可以用文件路径片段或命中行里的文字进一步筛选。在阅读器中选中文字并按 `Ctrl+F`，即可在当前文件中继续查找。按 `Esc` 返回原先的跨文件命中位置。

导出 CSV 会包含本轮已收集的全部命中。结果栏的二次筛选只影响显示。每个文件最多保留前 20,000 处命中供阅读和导出。

## 从源码构建

桌面端使用 Rust 和 Tauri 2。`src-tauri/src/` 实现归档读取、检索和桌面命令，`ui/` 包含随程序打包的 HTML、CSS、JavaScript 和图像资源。

在 Windows 上安装 Rust 的 `x86_64-pc-windows-msvc` 工具链、Visual Studio C++ Build Tools 和 Windows SDK，然后在项目根目录运行：

```powershell
.\build.bat
```

构建成功后，程序位于 `dist/日志检索工具.exe`。使用 WSL 交叉构建时，先准备 LLVM、`cargo-xwin` 和相同的 Rust 目标，再从项目根目录运行 `bash packaging/build-windows.sh`。
