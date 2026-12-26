# apiclient-shot · 青隼离屏截图工具

使用 Slint 的 `MinimalSoftwareWindow` 和软件渲染器，在内存里渲染工作台并输出 PNG。工具读取命令行参数或内置演示数据，不打开用户工作区，也不发送请求。截图可以核对布局、主题和中文显示。导入、发送、保存和卸载仍需单独测试。

## 用法

```bash
# 单张
cargo run -p apiclient-shot -- --out shot.png

# 多个标签页，每个一张
cargo run -p apiclient-shot -- --out-dir shots --tabs 0,3,5

# 带请求内容
cargo run -p apiclient-shot -- --out shot.png \
  --method POST --url "https://api.example.com/v1/users?page=1" \
  --param page=1 --param size=20 \
  --header "X-Demo=example"

# 指定尺寸与深色主题
cargo run -p apiclient-shot -- --out shot.png --width 720 --height 500 --theme 0

# 使用订单样例，分别查看设置中的外观、网络和脚本片段
cargo run -p apiclient-shot -- --out appearance.png --state order --overlay settings
cargo run -p apiclient-shot -- --out network.png --state order --overlay network
cargo run -p apiclient-shot -- --out snippets.png --state order --overlay snippets
cargo run -p apiclient-shot -- --out scene-menu.png --state order --overlay scenes
cargo run -p apiclient-shot -- --out save-menu.png --state order --overlay save
cargo run -p apiclient-shot -- --out review.png --state order --overlay run-scenes
cargo run -p apiclient-shot -- --out compact.png --state order --width 813 --height 600 --overlay scenes
```

### 参数

| 参数 | 说明 |
|---|---|
| `--out <路径>` | 输出单个 PNG |
| `--out-dir <目录>` | 输出目录，每个标签页一个 `tab-<n>.png` |
| `--tabs 0,3,5` | 要截的请求编辑器标签页（多个标签必须配 `--out-dir`） |
| `--tab <n>` | 单个标签页的简写 |
| `--width` / `--height` | 像素尺寸，默认 1320×840（组件的 `preferred-width/height`） |
| `--method` | HTTP 方法，默认 GET |
| `--url` | URL |
| `--param k=v` | 查询参数，可重复 |
| `--header k=v` | 请求头，可重复 |
| `--body <文本>` | 请求体 |
| `--body-mode <n>` | 请求体模式 |
| `--theme <n>` | 0 墨灰薄荷、1 素白薄荷、2 薄荷青、3 海盐蓝、4 蜜柚橙、5 陶土橙 |
| `--overlay settings\|network\|snippets` | 分别打开设置中的外观、网络或脚本片段。旧命令中的 `theme` 和 `more` 会打开外观，`settings-snippets` 会打开脚本片段 |

## 公开截图前

使用模拟数据和示例域名，逐项检查请求头、参数、响应、环境变量和路径。不要使用真实的业务数据或访问令牌。主目录说明文档的工作台示例可用以下命令生成。

```powershell
cargo run --locked -p apiclient-shot -- --demo --state success --theme 1 --out workbench.png
```

如果 Windows 链接工具无法处理长路径或中文目录，可把当前终端的 `CARGO_TARGET_DIR` 指向更短的可写路径。详见[贡献说明](../../CONTRIBUTING.md)。
