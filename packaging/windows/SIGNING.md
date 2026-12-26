# 青隼 Windows 正式签名

v0.1.0 是未签名预览版。以下流程适用于后续使用受信任证书的版本。签名构建必须显式指定 `-Sign`，全部验签通过后，才会在新输出目录的 `signed` 子目录内生成候选安装包。脚本不会上传或发布文件。带 `-TestPackage` 的验收包严禁分发。

## 构建前

- 使用受控的 Windows x64 构建机、Windows PowerShell 5.1 或 PowerShell 7、Windows SDK 的 SignTool、NSIS 3.13 Unicode 和项目指定的 Rust 工具链。确认构建机信任这些工具，允许执行本地打包脚本。签名回调使用同一版本的 PowerShell，遵守机器的执行策略。
- 在当前用户的个人证书库 `Cert:\CurrentUser\My` 预备由可信机构颁发的代码签名证书，确认证书在有效期内，签名者可使用对应私钥。与证书提供方核对完整的 40 位十六进制指纹及 RFC 3161 时间戳地址。指纹只用于选证书，文件和时间戳摘要均用 SHA-256。脚本不接受证书文件或密码，也不会创建、导入、信任或自动挑选证书。
- 使用仅构建账户可写的本地新目录，路径尽量短，支持中文和空格，避开命令行展开字符、网络位置和目录联接。确认时间戳服务及 Windows 信任验证可用。请勿把签名权限授予来自外部贡献者的构建作业。

## 操作

在仓库根目录执行。先通过离线测试，再按提示输入经核对的配置。SignTool 必须指向本机 Windows SDK 中的 `signtool.exe` 绝对路径。时间戳地址需为 HTTP 或 HTTPS，不能包含账户信息、查询参数或片段。

```powershell
.\packaging\windows\test-signing.ps1

$options = @{
    Sign = $true
    CertificateThumbprint = (Read-Host 'Code signing certificate thumbprint')
    TimestampUrl = (Read-Host 'RFC 3161 timestamp URL')
    SignTool = (Read-Host 'Absolute path to SDK signtool.exe')
    MakeNSIS = (Read-Host 'Absolute path to makensis.exe')
    OutDir = (Read-Host 'Fresh local output directory')
}
$package = & .\packaging\windows\build.ps1 @options
Get-FileHash -LiteralPath $package.FullName -Algorithm SHA256
```

默认从锁定的依赖构建主程序。可用 `-AppExe` 指定本次发布已核对的 x64 主程序。构建脚本只签名其暂存副本，原文件保持不变。

1. 先签主程序副本，交给 NSIS 打包。
2. NSIS 的 `!uninstfinalize` 回调在嵌入前签署卸载器，核对回写字节。构建器再次核验卸载器签名。
3. 最后签署安装包。三份文件都要通过 `signtool verify /pa /all /tw` 和 Windows Authenticode 验证，签名者指纹必须一致且具有时间戳。警告、超时错误或回调失败均会阻止生成正式成品。已存在的同名正式包不会被覆盖。

## 公开前复核

只取本次成功返回的 `signed\Qingsun-Setup-<版本>-x64.exe`。构建失败时丢弃整次暂存输出。不要从上级目录、`.nsis-*`、测试目录或旧的发布目录挑选文件。

在干净隔离的 Windows 机器上安装这份候选包。核对安装包和实际落地的 `apiclient.exe`、`卸载青隼.exe` 三者。逐一执行以下检查，核对签名者指纹、有效签名及时间戳，再验收安装、升级、保留工作区及卸载。现有 `test.ps1` 会重新生成独立测试包，正式包需另行验收。

```powershell
. .\packaging\windows\sign.ps1
$check = @{
    Tool = (Read-Host 'Absolute path to SDK signtool.exe')
    Thumbprint = (Read-Host 'Expected publisher certificate thumbprint')
}
foreach ($item in 'Setup','Installed app','Installed uninstaller') {
    Assert-QingsunSignature (Read-Host "$item absolute path") $check
}
```

仅在上述复核通过后，使用最终签名包的 SHA-256 摘要制作发布清单。任何文件变化都需重新检查。离线测试只覆盖参数校验及模拟的签名状态，无法替代真实证书、时间戳和成品安装验收。
