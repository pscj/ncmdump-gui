# NCM 批量转换

基于 Tauri 2 的 Windows / macOS 桌面程序，用于批量调用本机的 `ncmdump` 转换 `.ncm` 文件。本项目只提供图形界面，不下载、编译或打包 `ncmdump`。

应用同时只运行一个实例；再次启动时会显示并聚焦已有窗口。

## 使用前准备

自行准备适用于当前系统的 `ncmdump`（Windows 文件名为 `ncmdump.exe`）。程序会依次在以下位置查找它：

1. GUI 可执行文件所在目录；
2. macOS 中 `.app` 所在目录，即把 `ncmdump` 放在 `.app` 旁边；
3. 启动 GUI 时的当前工作目录；
4. macOS 常见安装目录：`/opt/homebrew/bin`、`/usr/local/bin`、`/opt/local/bin`；
5. 应用进程 `PATH` 中的目录。

从 Finder 启动的 macOS 应用可能不会继承终端的 `PATH`。如果 `ncmdump` 安装在其他目录，请把它放在 `.app` 旁边，或从已配置好 `PATH` 的终端启动 GUI。找不到命令时，点击「开始转换」会在处理记录中显示错误。macOS 上还需确保 `ncmdump` 具有可执行权限，例如执行 `chmod +x /path/to/ncmdump`。

## 使用方法

1. 点击「添加文件…」选择一个或多个 `.ncm` 文件，或点击「添加文件夹…」递归查找文件；也可以将文件或文件夹拖入窗口。重复添加的同一路径会去重。
2. 在列表中检查文件。勾选只用于「移除选中」，也可以清空列表。
3. 工具栏右侧的「写入歌词」默认开启。将 UTF-8 编码的同名 `.lrc` 放在 `.ncm` 旁边（例如 `歌曲.ncm` 对应 `歌曲.lrc`），程序会在转换成功后写入 FLAC 的 `LYRICS` 标签；不需要时可以关闭。
4. 「删除 NCM」和「删除 LRC」默认选中；每个文件转换成功、歌词处理完成后，会删除对应的源 `.ncm` 和同目录同名 `.lrc`，可以取消勾选以保留文件。转换或歌词写入失败时不会清理。点击「开始转换」，程序会处理列表中所有状态为「未处理」的文件，无需勾选；已完成、失败或已停止的文件不会再次处理。程序根据系统报告的可用 CPU 并行度确定同时运行的 `ncmdump` 进程数（不超过本次待处理文件数），并显示本次任务的逐文件状态、总体进度和处理记录。
5. 转换期间点击「停止转换」，尚未开始的文件将不再处理；已经启动的转换会继续完成。

GUI 仅向 `ncmdump` 传入源文件路径，不指定输出目录；输出文件的位置和格式由所使用的 `ncmdump` 决定。歌词文件中的网易云 JSON 行会转换为标准 LRC 时间戳和文本，仅含时间戳、没有歌词文本的行会被去掉，其余 LRC 行保持原样。输出为 MP3 时不会嵌入歌词，并会保留同名 LRC；歌词缺失时会跳过。清理失败会记录原因，转换仍显示为完成。当前扫描只识别小写扩展名 `.ncm`。

## 本地开发

需要 Node.js、npm、Rust 工具链，以及当前平台的 Tauri 2 系统依赖。CI 使用 Node.js 22。平台依赖和安装方法见 [Tauri 官方文档](https://v2.tauri.app/start/prerequisites/)。

```sh
npm ci
npm run tauri dev
```

清理过依赖目录后，先运行 `npm ci` 即可重新安装。单独运行 `npm run dev` 只会启动 Vite 前端；文件扫描和转换需要 Tauri 桌面进程。

## 构建与测试

```sh
npm run build
cargo test --manifest-path src-tauri/Cargo.toml
npm run build:dmg # macOS：生成 .app 和 DMG
npm run tauri build # Windows：生成便携 EXE
```

前端构建结果位于 `dist-web/`。macOS 的应用为 `src-tauri/target/release/bundle/macos/ncmdump-gui.app`，安装包为 `src-tauri/target/release/bundle/dmg/ncmdump-gui_<版本>_<架构>.dmg`；文件名为英文，系统显示的应用名称为「NCM 批量转换」。`build:dmg` 先构建 `.app`，再直接生成并校验 DMG，避免打包过程中挂载和卸载临时镜像。Windows 只生成 `src-tauri/target/release/ncmdump-gui.exe`。这些构建目录和 `node_modules/` 都可重新生成，已加入 `.gitignore`。构建及测试无需安装 `ncmdump`；实际转换时才需要它。

GitHub Actions 在 macOS（Apple Silicon 和 Intel）及 Windows 上运行前端构建、Rust 测试和桌面打包，工作流见 [`.github/workflows/autobuild.yml`](.github/workflows/autobuild.yml)。推送到 `main` 或 `dev`、提交 Pull Request 时会自动运行，也可以在 Actions 页手动运行 `GUI`。运行完成后，从该次运行的 Artifacts 下载 `ncmdump-gui-macos`（Apple Silicon DMG）、`ncmdump-gui-macos-intel`（Intel DMG）或 `ncmdump-gui-windows-portable`（EXE）。将已提交的版本标签（如 `v0.2.5`）推送到 GitHub 后，工作流会在三个构建都成功时创建同名 Release，并附上两个 DMG 和 EXE。若需给已有 Release 补传 Intel DMG，可在 Actions 页手动运行 `GUI` 并填写 `release_tag`。

### Windows 便携 EXE

在 Windows 上执行 `npm run tauri build`，会生成 `src-tauri/target/release/ncmdump-gui.exe`，不生成安装包。CI 会把它上传为 `ncmdump-gui-windows-portable`。用户运行它无需安装 Node.js、Rust 或 C++ 构建工具，但系统需要 WebView2 Runtime，并须自行准备外部的 `ncmdump.exe`。

## 项目结构

| 路径 | 用途 |
| --- | --- |
| `src/`、`index.html` | 图形界面与交互逻辑 |
| `src-tauri/src/main.rs` | 文件扫描、查找并调用 `ncmdump`、转换任务管理 |
| `src-tauri/tauri.conf.json` | 桌面窗口与打包配置 |
| `.github/workflows/autobuild.yml` | macOS / Windows 自动构建 |

## 常见问题

- **提示找不到 `ncmdump`**：确认文件名、放置位置和可执行权限；重新启动 GUI 后再试。
- **部分文件没有加入列表**：当前只识别小写 `.ncm`；无法读取的目录会在处理记录中显示原因。
- **显示转换失败**：GUI 会记录 `ncmdump` 的错误输出或退出状态。请先在终端用同一个文件验证 `ncmdump` 能否正常运行。
