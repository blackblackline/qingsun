# 青隼 · Qingsun

[中文使用指南](README.zh-CN.md) · [English](#english) · [更新记录](CHANGELOG.md) · [参与开发](CONTRIBUTING.md) · [安全说明](SECURITY.md) · [GPL-3.0-only](LICENSE)

青隼是一款 Windows x64 本地 HTTP 调试工具，界面为简体中文。把 Postman 集合或一条 cURL 命令迁进来，左边改请求，右边看响应。同一个接口的正常输入、边界值和异常输入可以分别存成测试场景。

![青隼工作台，左侧为请求编辑区，右侧为响应，使用模拟数据](docs/images/workbench.png)

## 下载与安装

**[v0.1.0-r5 预览版](https://github.com/blackblackline/qingsun/releases/tag/v0.1.0-r5) · Windows x64 · 未签名**

Windows 可能提示发布者未知或显示 SmartScreen 警告。SHA-256 只能核对文件是否与清单一致，无法验证发布者身份。来源不确定或校验值不符时，请勿运行。

1. 从同一版本下载 [Qingsun-Setup-0.1.0-x64-r5.exe](https://github.com/blackblackline/qingsun/releases/download/v0.1.0-r5/Qingsun-Setup-0.1.0-x64-r5.exe) 和 [SHA256SUMS.txt](https://github.com/blackblackline/qingsun/releases/download/v0.1.0-r5/SHA256SUMS.txt)。
2. 在下载目录打开 PowerShell，执行下方命令，将输出的 `Hash` 与清单中安装包对应的 SHA-256 逐位比对。
3. 确认文件来源并校验通过后，按当前用户安装。在「安装目录」输入新路径，或点击「浏览」选择可写的本地空文件夹。安装前核对路径，程序和 `workspace` 都将放在这里。

```powershell
Get-FileHash -Algorithm SHA256 -LiteralPath .\Qingsun-Setup-0.1.0-x64-r5.exe
```

本版安装包 SHA-256 为 `85331d3243aa3c1db93ae6f00e5dc78d26abb641ae9cd3c1bfbf01343e2070ba`。

**从旧版升级**　请先保存编辑、退出青隼，并备份完整的 `workspace`。选择原安装目录覆盖安装即可保留数据。r5 是 0.1.0 的预览修订版，程序内仍显示 0.1.0。

## 调试第一个接口

1. 在左侧「新建」菜单或空白首页选择「导入 Postman / cURL」。默认可以多选或拖入 Postman 集合和环境 JSON 文件，也可以切换到「粘贴文本」输入 JSON 或 cURL 命令。检查预览后确认导入。若本地已有测试服务，可试用 `curl http://127.0.0.1:8080/health`。
2. 检查地址、环境、鉴权和继承的脚本。标为待核对的接口需先打开「核对导入」，对照原文处理后才能发送。其他接口可继续使用。
3. 修改参数后点「发送」试跑。点「保存接口」更新基础请求。想保留另一组输入时，从保存菜单选择「另存为测试场景」。以后可从场景菜单新建场景或切回「基础请求」。

**迁入前请备份原始集合和环境文件。** 青隼适合一次导入、随后在本地维护。Postman 脚本 API 和 cURL 选项仅部分兼容，静态检查无法判断任意 JavaScript 的行为。请只导入可信内容，先在测试服务上对照验证。

## 数据与卸载

工作区位于 `apiclient.exe` 旁的 `workspace`，同一时间仅允许一个实例写入。升级、迁移或卸载前，退出青隼并备份整个目录，包含隐藏文件。**从源码运行时，请在 `cargo clean` 前备份。**

Windows DPAPI 按当前账户加密专用凭据和受保护的导入原文。更换设备或账户后需重新填写凭据。普通变量、手填请求头、脚本和导出文件可能包含明文。请勿公开工作区、真实请求截图或原始导出。

退出青隼后，从 Windows「已安装的应用」卸载。若系统限制卸载项登记，应用可能不在列表中。可在开始菜单搜索「卸载青隼」，或运行安装目录中的 `卸载青隼.exe`。默认保留数据，取消勾选并再次确认会删除整个工作区，包括其中的导出文件。

## 从源码运行

安装 rustup 管理的 x64 MSVC 版 Rust、Visual Studio Build Tools 的 C++ 桌面开发工具和 Windows SDK。在仓库根目录运行

```powershell
cargo run --locked --release -p apiclient-ui --bin apiclient
```

工具链由 `rust-toolchain.toml` 锁定。详见[构建与测试](CONTRIBUTING.md)和[制作 Windows 安装包](packaging/windows/README.md)。

| 目录 | 职责 |
| --- | --- |
| [apiclient-core](crates/apiclient-core) | HTTP、脚本、断言、导入和存储 |
| [apiclient-ui](crates/apiclient-ui) | Slint 工作台、测试场景和桌面入口 |
| [apiclient-dpapi](crates/apiclient-dpapi) | Windows 凭据保护 |
| [apiclient-shot](crates/apiclient-shot) | 用模拟数据离线渲染界面 |
| [xtask](xtask) | 依赖策略检查 |

青隼采用 [GNU GPL 第 3 版，仅限该版本](LICENSE)。第三方依赖保留各自的许可证。参见[依赖清单](docs/DEPENDENCIES.md)和[行为准则](CODE_OF_CONDUCT.md)。

## English

Qingsun is a local HTTP client for Windows x64 with a Simplified Chinese interface. Import a Postman collection or cURL command, edit requests beside their responses and save multiple test scenarios per endpoint.

The [v0.1.0-r5 preview](https://github.com/blackblackline/qingsun/releases/tag/v0.1.0-r5) is **unsigned**. Compare the installer hash with `SHA256SUMS.txt` using the PowerShell command above. A matching hash cannot verify the publisher. Do not run an untrusted download. For a source build, see [Contributing](CONTRIBUTING.md).

Choose **新建 → 导入 Postman / cURL** to select or drop multiple Postman files. Use **粘贴文本** to paste JSON or a cURL command. Check the preview before confirming.

Back up original collections and environments. Only some Postman APIs and cURL options are supported. Imported scripts can execute. Use trusted input, review flagged requests via **核对导入**, and test against a local service before pressing **发送** on a real endpoint.

Close Qingsun and back up the entire `workspace` next to `apiclient.exe` before upgrading or running `cargo clean`. Ordinary fields can contain plaintext. See [Security](SECURITY.md) before sharing any data. If Windows blocks uninstall registration, run `卸载青隼.exe` in the installation folder. Uninstall keeps the workspace by default.
