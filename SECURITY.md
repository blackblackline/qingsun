# Security and privacy

## 安全反馈

青隼 v0.1.0 和 v0.1.0-r5 均为 Windows 预览版。安装包、主程序和卸载程序均未做代码签名。请从本仓库的 Releases 获取文件。SHA-256 可以检查下载文件是否与发布的清单一致，无法证明发布者身份。若系统或组织策略禁止运行，请停止安装。

如果发现安全问题，请在仓库的 [Security → Report a vulnerability](https://github.com/blackblackline/qingsun/security/advisories/new) 私下提交。若入口不可用，可在 Issues 仅请求维护者提供私密联系方式。请勿在公开讨论中披露漏洞细节、真实工作区、内部网址、请求记录或密钥。

## Reporting a vulnerability

Both v0.1.0 and v0.1.0-r5 are unsigned Windows previews. Use [Security → Report a vulnerability](https://github.com/blackblackline/qingsun/security/advisories/new) to share the affected version, Windows version, impact and a minimal example using synthetic data. If the private reporting option is unavailable, open an issue requesting a private contact without describing the vulnerability. Never attach real workspaces, tokens or internal service URLs.

## Trust boundaries

* Imports can carry scripts, authorization, inherited settings and external destinations. Inspect content and use a local test service first. The compatibility review recognizes known unsupported cases. It cannot certify arbitrary JavaScript as safe.
* The Windows build stores dedicated secrets and protected import fragments in the workspace using current-user DPAPI. It does not protect against programs already running as that user.
* Ordinary parameters, manually typed headers, script constants, proxy URLs, response text and custom fields can contain plaintext. Redaction is best effort. Treat exports, screenshots, example responses and backups as sensitive.
* Check the target environment before sending or running a collection. Use a trusted workspace directory writable only by your account. Do not share the directory with untrusted users.
* Uninstalling with the default checkbox retains data. Explicit deletion removes the whole workspace after confirmation. Copies outside it remain.

If a real secret enters a report or repository, revoke or rotate it promptly and contact the maintainer. Removing it from the latest revision does not remove older copies.
