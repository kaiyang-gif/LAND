# WinIsland (`win-dynamic-island`)

纯 Rust 编写的 Windows 灵动岛桌面工具，支持：

- **音乐界面联动**：基于 Windows SMTC（`GlobalSystemMediaTransportControlsSessionManager`），联动网易云音乐、QQ 音乐、Spotify、浏览器播放器等。
- **微信 / QQ 消息上岛**：通过 `UserNotificationListener` 轮询系统 Toast 通知并弹出 6 秒横幅预览与历史列表。
- **4K 屏幕录制 + 系统音频内录 + H.265/HEVC 硬编**：基于 `windows-capture 2.0.1` + 纯 Win32 WASAPI Loopback（自动静音补帧防音画漂移）+ `ffmpeg` 无损快封装；HEVC 不可用时自动回退至 H.264。
- **全局快捷键**：`Ctrl + Shift + R` 开始/停止录屏，`Ctrl + Shift + P` 暂停/恢复录屏。
- **实时汇率计算与转换**：内置免 Key 开放汇率源 `open.er-api.com`，支持常见币种双向即时换算。

---

## 一、上传到 GitHub 自动打包（推荐）

1. 在 GitHub 新建一个仓库（例如 `win-dynamic-island`）。
2. 将本项目**全部文件（包括隐藏目录 `.github/workflows/build-windows.yml`）**推送到仓库根目录：

   ```bash
   git init
   git add .
   git commit -m "init win-dynamic-island"
   git branch -M main
   git remote add origin https://github.com/<你的用户名>/win-dynamic-island.git
   git push -u origin main
   ```

   > 注意：如果使用 GitHub 网页拖拽上传，可能会漏掉 `.github` 隐藏目录；请确保仓库里存在 `.github/workflows/build-windows.yml`。

3. 推送后进入仓库的 **Actions** 页面，等待 **Build Windows Package** 工作流运行完成（也可手动点击 **Run workflow**）。
4. 在完成的任务底部 **Artifacts** 中下载 `win-dynamic-island-windows-x64.zip`。
5. 若想自动发布到 **Releases** 页面，打一个 `v` 开头标签并推送即可：

   ```bash
   git tag v0.2.0
   git push origin v0.2.0
   ```

---

## 二、安装与使用

解压下载的 `win-dynamic-island-windows-x64.zip` 后，有两种用法：

- **直接运行**：双击 `win-dynamic-island.exe`（便携绿色版）。
- **本地安装（含快捷方式 / 可选开机自启）**：在解压目录右键 PowerShell 执行：

  ```powershell
  powershell -ExecutionPolicy Bypass -File .\install.ps1
  ```

  卸载时执行 `install.ps1` 同级或 `%LOCALAPPDATA%\WinIsland\uninstall.ps1`。

---

## 三、常见问题与说明

1. **依赖版本与 v2 编译修复说明**：
   - `Cargo.toml` 锁定了 `eframe = "0.38.1"`（需要 Rust ≥ 1.95，工作流使用 `stable` 工具链）、`windows = "0.62.2"` 和 `windows-capture = "2.0.1"`。
   - v2 已修复首次 GitHub Actions 构建中的问题：补齐 `Win32_System_Com_StructuredStorage` 与 `Win32_System_Variant` 特性（`IMMDevice::Activate`）、将 `InternalCaptureControl` 改为从 `windows_capture::graphics_capture_api` 导入、将 `item.size()` 改为 `(i32, i32)` 元组解构，并将 `ui.id()` 更新为 `ui.scope_id()`。
2. **微信 / QQ 通知权限**：
   - 需在微信与 QQ 内开启“使用系统通知”，并确认 Windows 系统通知未屏蔽它们。
   - 部分 Windows 版本上未签名的普通 `.exe` 可能被限制读取 `UserNotificationListener`；若界面提示未获授权，需打包 MSIX Sparse Package 并声明 `userNotificationListener` 权限。
3. **4K 录屏音视频合流**：
   - 开启“系统音频内录”后，程序会在录屏结束时调用系统 `PATH` 中的 `ffmpeg` 执行 `-c:v copy -c:a aac` 无损快封装。若本机未安装 `ffmpeg`，视频与 `.audio.wav` 音轨会同时保留在 `%USERPROFILE%\Videos` 下。
   - 若出现 HEVC 回退到 H.264 的提示，请确认已安装 Windows **HEVC 视频扩展** 及最新显卡驱动。
4. **本地编译**：

   ```powershell
   cargo build --release
   ```
