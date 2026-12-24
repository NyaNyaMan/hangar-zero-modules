# 模块仓库与通信协议规范（PLUGIN_SPEC v1）

本文档定义 Hangar Zero 宿主微内核与远程模块仓库、模块包、声明式表单（`ui_schema`）及子进程通信的统一契约。

---

## 1. 仓库总索引：`registry.json`

托管于静态仓库主分支、npm 包或本地测试源。宿主刷新「模块仓库」时拉取此 JSON 文件。

```json
{
  "schema_version": 1,
  "updated_at": "2026-12-24T00:00:00Z",
  "runtimes": {
    "ffmpeg": {
      "version": "7.1",
      "optional": false,
      "win-x64": {
        "archive_type": "zip",
        "binary_path": "ffmpeg-7.1-essentials_build/bin/ffmpeg.exe",
        "extra_binaries": ["ffprobe.exe"],
        "mirrors": [
          "https://mirror.example.cn/hangar-zero/runtimes/ffmpeg-7.1-win64.zip",
          "https://github.com/GyanD/codexffmpeg/releases/download/7.1/ffmpeg-7.1-essentials_build.zip"
        ],
        "sha256": "REPLACE_WITH_64_HEX_LOWERCASE_SHA256",
        "size_bytes": 89128960
      }
    },
    "yt-dlp": {
      "version": "2026.12.01",
      "optional": false,
      "supports_self_update": true,
      "win-x64": {
        "archive_type": "exe",
        "binary_path": "yt-dlp.exe",
        "mirrors": [
          "https://mirror.example.cn/hangar-zero/runtimes/yt-dlp-2026.12.01.exe",
          "https://github.com/yt-dlp/yt-dlp/releases/download/2026.12.01/yt-dlp.exe"
        ],
        "sha256": "REPLACE_WITH_64_HEX_LOWERCASE_SHA256",
        "size_bytes": 18874368
      }
    },
    "deno": {
      "version": "2.2.0",
      "optional": true,
      "win-x64": {
        "archive_type": "zip",
        "binary_path": "deno.exe",
        "mirrors": [
          "https://mirror.example.cn/hangar-zero/runtimes/deno-2.2.0-win64.zip",
          "https://github.com/denoland/deno/releases/download/v2.2.0/deno-x86_64-pc-windows-msvc.zip"
        ],
        "sha256": "REPLACE_WITH_64_HEX_LOWERCASE_SHA256",
        "size_bytes": 45088768
      }
    }
  },
  "modules": [
    {
      "id": "twitter-gif",
      "name": "Twitter GIF 转换",
      "description": "将推文动图转为高质量可保存 GIF",
      "version": "0.1.0",
      "category": "media",
      "network_scope": "global",
      "requires_runtimes": ["yt-dlp", "ffmpeg"],
      "packages": {
        "win-x64": {
          "format": "tgz",
          "mirrors": [
            "https://registry.npmmirror.com/@hangar-zero/twitter-gif/-/twitter-gif-0.1.0.tgz",
            "https://github.com/<user>/<repo>/releases/download/twitter-gif-v0.1.0/twitter-gif-0.1.0.tgz"
          ],
          "sha256": "REPLACE_WITH_64_HEX_LOWERCASE_SHA256",
          "size_bytes": 524288
        }
      }
    }
  ]
}
```

### 字段说明
- `network_scope`（必填）：标识模块运行时的网络依赖范围，仓库界面以克制单色标签展示：
  - `"offline"`：纯本地离线（标签：`纯本地`）
  - `"cn"`：国内网络可直连（标签：`国内直连`）
  - `"global"`：通常需国际网络环境（标签：`国际网络`）
- `requires_runtimes`：声明模块运行依赖的共享运行时 ID（如 `["ffmpeg"]`、`["yt-dlp", "ffmpeg"]`）。
- `packages["win-x64"].format`：`"tgz"` 或 `"zip"`（缺失时按首个镜像 URL 扩展名推断）。
- `packages["win-x64"].mirrors`：有序下载源数组，首选国内免代理 `npmmirror`，备选 GitHub Releases。
- `packages["win-x64"].sha256`：必填的 64 位十六进制 SHA-256 摘要（大小写不敏感比较）。

---

## 2. 模块包格式、多源下载与解压规范

### 2.1 多源下载容灾策略
1. 按 `mirrors` 数组顺序依次尝试请求，遵循宿主全局代理设置（`system` / `custom` / `none`）；若用户在设置中配置了 `github_mirror_prefix`，宿主会在每条 `https://github.com/...` 官方源前自动插入 `<prefix><url>`，形成「国内直连镜像 → 可配置加速前缀 → 官方源」三级容灾。
2. 连接超时设为 **3–5 秒**（默认 `4s`），遇连接失败、非 `2xx` 响应或读取中断立即丢弃当前临时文件并切换下一镜像源。
3. 流式写入临时文件同时按已下载字节 / `Content-Length` 推送实时百分比进度并增量计算 `SHA-256`；下载完成后与索引中的 `sha256` 严格比对，**校验失败必须立即删除临时文件并切源重试**。
4. 全部镜像失败时返回汇总错误（含各源失败原因），不得在 `modules/` 或 `runtimes/` 下残留半成品目录或临时文件。
5. **便携运行时提取**：单文件 `exe` 直接原子落盘至 `%LOCALAPPDATA%\HangarZero\runtimes\<id>\<binary>`；`zip` / `tgz` 仅提取 `binary_path` 与 `extra_binaries`（如 `ffprobe.exe`）到目标目录，随后删除临时压缩包。`deno` 标记为 `optional: true`，仅在需要时按需安装。

### 2.2 压缩包格式与安全解压
- 宿主同时支持 `.tgz`（`gzip + tar`）与 `.zip`。
- **`.tgz` 剥离规则**：npm 打包生成的 `.tgz` 默认包含顶层 `package/` 目录，解压时**必须自动剥离 `package/` 前缀**，使 `manifest.json` 与可执行文件直接落盘至 `%LOCALAPPDATA%\HangarZero\modules\<id>\`。
- **`.zip` 剥离规则**：若归档内所有条目均位于同一顶层目录下且该目录下包含 `manifest.json`，自动剥离该单层目录前缀；否则直接解压至目标目录。
- **路径穿越防护（Zip-Slip）**：严格拒绝任何包含 `..`、盘符前缀或绝对路径的归档条目；跳过符号链接与设备文件。
- **原子安装与更新**：先解压至临时 staging 目录 → 读取并校验 `manifest.json`（必填字段、合法 `id`、匹配 `version`）→ 校验通过后替换 `%LOCALAPPDATA%\HangarZero\modules\<id>\`；离线导入流程复用同一解压与校验管线。

---

## 3. 模块清单：`manifest.json` 与 `ui_schema`

每个模块包根目录（剥离 `package/` 后）必须包含 `manifest.json`：

```json
{
  "id": "demo-echo",
  "name": "示例模块（本地回显）",
  "version": "0.1.0",
  "description": "演示 7 种 ui_schema 控件与 JSON-Lines 实时进度输出",
  "category": "diagnostic",
  "network_scope": "offline",
  "requires_runtimes": [],
  "entry": {
    "win-x64": {
      "command": "worker.cmd",
      "args": []
    }
  },
  "ui_schema": [
    {
      "key": "title",
      "label": "任务名称",
      "type": "text",
      "default": "模拟模块验证",
      "required": true
    },
    {
      "key": "steps",
      "label": "模拟步数",
      "type": "number",
      "default": 10,
      "min": 1,
      "max": 100,
      "step": 1
    },
    {
      "key": "preset",
      "label": "预设模式",
      "type": "select",
      "default": "fast",
      "options": [
        { "label": "快速", "value": "fast" },
        { "label": "详细日志", "value": "verbose" }
      ]
    },
    {
      "key": "overwrite",
      "label": "覆盖已有输出",
      "type": "checkbox",
      "description": "同名文件存在时直接覆盖",
      "default": false
    },
    {
      "key": "input_file",
      "label": "单个输入文件",
      "type": "file",
      "accept": ["mp4", "mkv", "mov"]
    },
    {
      "key": "input_files",
      "label": "批量输入文件（支持拖拽）",
      "type": "files",
      "description": "可点击选择或直接将文件拖入虚线框"
    },
    {
      "key": "output_dir",
      "label": "输出目录",
      "type": "directory",
      "placeholder": "未选择"
    }
  ]
}
```

### `ui_schema` 控件规范

| `type` | 兼容别名 | 渲染控件 | 返回值类型 | 常用属性 |
| :--- | :--- | :--- | :--- | :--- |
| `text` | — | 单行文本输入框 | `string` | `placeholder`, `default`, `required` |
| `number` | — | 等宽数字输入框（`tabular-nums`） | `number` | `min`, `max`, `step`, `default`, `required` |
| `select` | — | 下拉选择框 | `string` | `options: [{ label, value }]`, `default`, `required` |
| `checkbox` | `boolean` | 极简开关/复选控件 | `boolean` | `description`, `default` |
| `file` | `path`（`mode: "file"`） | 等宽路径输入 + 系统单文件选择 | `string` | `accept?: string[]`, `placeholder`, `required` |
| `files` | — | 多文件列表 + 选择按钮 + 原生拖拽区 | `string[]` | `accept?: string[]`, `description`, `required` |
| `directory` | `path`（`mode: "directory"`） | 等宽路径输入 + 系统目录选择 | `string` | `placeholder`, `required` |

`entry["win-x64"].command` 为相对于模块安装目录的路径，宿主校验其解析结果必须位于模块目录之内。

---

## 4. 宿主与模块子进程通信协议

### 4.1 进程启动约束
- Windows 下所有子进程（业务模块、`yt-dlp -U`、`taskkill`、版本探测）**必须附加 `CREATE_NO_WINDOW (0x08000000)`**，配置 `stdin: null`、`stdout: piped`、`stderr: piped`、`kill_on_drop: true`。
- `.exe` 直接启动；`.cmd` / `.bat` 通过 `cmd.exe /C <abs_script_path> ...args` 启动，工作目录设为模块安装目录。

### 4.2 宿主注入的环境变量
| 环境变量 | 说明 |
| :--- | :--- |
| `HANGAR_PARAMS_JSON` | 表单提交参数的 UTF-8 JSON 字符串 |
| `HANGAR_PARAMS_FILE` | 指向含相同 UTF-8 JSON 的临时文件路径（适用于大批量文件列表参数，任务结束自动清理） |
| `HANGAR_MODULE_DIR` | 当前模块的本地安装目录绝对路径 |
| `HANGAR_FFMPEG_PATH` | 已探测/绑定的 `ffmpeg.exe` 绝对路径（未就绪时省略） |
| `HANGAR_YTDLP_PATH` | 已探测/绑定的 `yt-dlp.exe` 绝对路径（未就绪时省略） |
| `HANGAR_DENO_PATH` | 已探测/绑定的 `deno.exe` 绝对路径（可选增强，未就绪时省略） |
| `HTTP_PROXY` / `HTTPS_PROXY` / `ALL_PROXY` | 依据宿主全局代理配置自动透传（大小写双写）；`none` 模式下显式清除 |

### 4.3 `stdout` JSON-Lines 协议（UTF-8，每行一条 JSON，需即时 flush）

1. **进度更新（`progress`）**
```json
{"type":"progress","percent":42.5,"stage":"transcoding","message":"正在处理 17/40"}
```
2. **结构化日志（`log`）**
```json
{"type":"log","level":"info","message":"detected ffmpeg 7.1"}
```
3. **成功结果（`result`）**
```json
{"type":"result","success":true,"summary":"已完成 10 项处理","output_path":"C:\\Users\\demo\\out"}
```
4. **错误信息（`error`）**
```json
{"type":"error","code":"MISSING_INPUT","message":"输入文件不存在"}
```

- **降级与容错**：非 JSON 格式的 `stdout` 行统一按原始 `stdout` 日志收集，不得中断解析器；`stderr` 逐行按 `stderr` 流收集。
- **日志去重标识**：宿主为每个任务的每条日志分配任务内单调递增的 `seq: u64` 随 `task://log` 事件与历史记录下发，前端结合 StrictMode 监听清理与 `seq` 去重确保单条日志零重复。
- **退出码与取消**：退出码 `0` 标记 `completed`，非 `0` 标记 `failed`（优先展示 `error` 消息）；用户取消任务时先执行 `taskkill /PID <pid> /T /F` 清理整棵进程树，再调用 `child.kill()`。
