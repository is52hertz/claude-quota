# claude-quota

一个 **macOS 本地** CLI 小工具：检查当前 Claude Code 账号的额度 / 限额窗口使用情况。

- 只在本机运行，**不上传任何数据**
- **不记录** prompt / response / token 日志
- 从 macOS Keychain 读取 Claude Code 的 OAuth 凭证，请求 Claude 官方 usage 接口
- 输出当前套餐、5h / 7d / Opus 等限额窗口的使用百分比与 reset 时间

## 安装（预编译二进制，推荐）

macOS（Apple Silicon / Intel 均支持）一行安装：

```sh
curl --proto '=https' --tlsv1.2 -LsSf \
  https://github.com/is52hertz/claude-quota/releases/latest/download/claude-quota-installer.sh | sh
```

脚本会下载对应架构的二进制并安装到 `~/.local/bin`（请确保该目录在 `PATH` 中）。
也可到 [Releases](https://github.com/is52hertz/claude-quota/releases) 页面手动下载 `.tar.xz` 包。

> 通过浏览器手动下载的二进制，首次运行可能被 macOS Gatekeeper 拦截；可执行
> `xattr -d com.apple.quarantine <path>/claude-quota` 解除（用上面的 `curl | sh` 安装则不受影响）。

## 从源码构建 — 安装开发工具（mise 优先）

本项目用 [mise](https://mise.jdx.dev/) 管理工具链，无需手动安装 rustup。

全局安装 Rust：

```sh
mise use -g rust
rustc --version
cargo --version
```

在项目内（仓库已带 `mise.toml`，会自动选用）：

```sh
mise use rust
cargo build --release
```

## 构建 / 运行 / 安装

```sh
# 构建（release）
cargo build --release

# 直接运行（开发期）
cargo run --              # 自动选择凭证并显示额度
cargo run -- --list       # 列出可检测到的凭证

# 安装到 PATH
cp target/release/claude-quota /usr/local/bin/claude-quota
```

## 用法

```text
claude-quota                       # 自动选择可用凭证并显示额度
claude-quota --list                # 列出检测到的 Claude Code Keychain service（不显示 token）
claude-quota --service "<name>"    # 指定某个 service 查询
claude-quota --json                # 输出 JSON（含解析后的 windows 与原始响应 raw）
claude-quota --debug               # 输出诊断信息到 stderr（不含任何 secret）
claude-quota --no-cache            # 跳过缓存，强制请求
claude-quota --cache-ttl 60        # 设置缓存秒数（默认 60）
claude-quota config show           # 查看 / 管理配置（见下「配置」）
```

### 输出示例

在交互式终端中，每个限额窗口显示为「进度条 + 百分比 + reset 时间」，进度条与百分比按使用率着色
（绿 <50%、黄 50–79%、红 ≥80%）：

```text
Claude Ultra · default_claude_max_20x
Claude Code-credentials

5h     ░░░░░░░░░░░░░░░░░░░░    0%
7d     ████████████████████  100%   resets in 1d 17h (12-11 17:00)
Fable  █████████████░░░░░░░   65%   resets in 1d 17h (12-11 17:00)   33%/50% of 7d

7d 来源   Claude Code 100% · Chats 0% · Cowork 0% · Other 0%
超额用量  未开启
```

- 颜色与明暗层次仅在交互式终端启用；输出被**管道/重定向**或设置了 `NO_COLOR` 环境变量时自动关闭样式。
- 被**管道/重定向**时进一步降级为无进度条的纯文本（`claude-quota | grep` 仍可用）。
- `--json` 输出不受样式影响。

> **窗口随账号动态显示**：固定显示 `5h`（session）与 `7d`（weekly 合计），模型/入口限额按账号实际情况显示
> （如 `Sonnet`、`Opus`、`Fable` 等）。没有 reset 时间的窗口（如尚未起算的 0% 限额）省略 `resets in`。
> 当响应包含 `seven_day_breakdown` / `weekly_scoped_shares` / `spend` 时，下方会按亮度深浅展示 7d 各入口来源占比与超额用量状态。

### `--list` 示例

```text
SERVICE                           OAUTH  PLAN   TIER                   MODIFIED
*Claude Code-credentials-c75681fc  yes    max    default_claude_max_5x  2026-06-24 05:32
 Claude Code-credentials-1ec6ac84  yes    pro    default_claude_ai      2026-06-11 13:25
 ...

* = 默认自动选择（最近修改）
```

## 扩展：`claude-quota-tui` — 全屏历史 / 消耗梯度面板

一个**可选的独立扩展**，做成类似 btop 的全屏面板：每分钟自动采样额度，并为每个限额窗口画出
**盲文（braille）历史趋势图**——上方是使用率水位图（0–100，按使用率渐变着色），下方是更细的
**消耗速率图**（%/min，冷→热着色），表头给出当前百分比、趋势箭头、速率、预计耗尽 ETA 与 reset 时间。

> **与原工具隔离**：扩展是**另一个二进制** `claude-quota-tui`，重依赖（ratatui 终端框架）只编进它；
> slim 的 `claude-quota` 体积与依赖**完全不受影响**。装不装、删不删都互不干扰。

### 安装扩展

与 slim 安装方式相同，装到同一个 `~/.local/bin`：

```sh
curl --proto '=https' --tlsv1.2 -LsSf \
  https://github.com/is52hertz/claude-quota/releases/latest/download/claude-quota-tui-installer.sh | sh
```

或从源码安装（需 Rust 工具链）：

```sh
cargo install --git https://github.com/is52hertz/claude-quota claude-quota-tui
```

> 卸载只需删除 `claude-quota-tui` 这一个文件，slim 工具不受影响。两者 lockstep 同版本发布，
> 建议保持同一版本。

### 用法

```text
claude-quota-tui                 # 打开全屏面板（默认每 60s 采样、显示最近 60 分钟）
claude-quota-tui --interval 30   # 采样间隔秒数（最小 5）
claude-quota-tui --since 120     # 显示最近多少分钟的历史
claude-quota-tui --service "<name>"  # 指定某个 Keychain service
# 退出：q / Esc / Ctrl-C ；设置 NO_COLOR 可关闭颜色
```

- 采样历史写入 `~/.cache/claude-quota/history.jsonl`（JSON Lines，**不含任何 token**，自动按约 7 天上限裁剪）。
- 梯度需要 **≥2 个采样点**才能算出，刚启动的前一两分钟会显示「测量中」。
- 窗口 reset 时使用率骤降，会在趋势图上自然呈现为一道断崖。
- 每个采样点都带**真实时间戳**，横轴按真实时间铺开；**中断采样**（关掉面板 / 休眠 / 连续报错）超过约
  2.5× 采样间隔，以及历史尚未覆盖到的时间，会显示为一段**深灰填充**（与有数据的彩色清楚分开），
  而不是用旧值假装一条平直线（单次漏采会平滑桥接）。
- 消耗速率图自动缩放，并对有数据的列保底 1 个点：即便旁边出现高速率尖峰，**很小的速率也不会消失**
  （会以一条贴底细线显示）。

## 工作原理

1. 用 `security dump-keychain ~/Library/Keychains/login.keychain-db` **只读元数据**枚举所有
   `Claude Code-credentials` / `Claude Code-credentials-*` 这类 service（不读取、不打印密码）。
2. 自动模式按 **修改时间最新** 选择目标 service（通常即当前账号），从而尽量避免多余的 Keychain 授权弹窗。
3. 用 `security find-generic-password -s <service> -w` 读取该 service 的 JSON 负载，只取
   `claudeAiOauth.accessToken`。
4. 请求 `GET https://api.anthropic.com/api/oauth/usage` 与 `GET https://api.anthropic.com/api/oauth/profile`，均带
   `Authorization: Bearer <token>` 与 `anthropic-beta: oauth-2025-04-20`（前者取限额窗口与来源拆分，后者取实时套餐名与 tier，避免 Keychain 中登录快照过时；profile 失败时静默回退到 Keychain 字段）。
5. 解析响应中的限额窗口、来源占比与超额用量状态并展示；成功结果写入本地缓存。

## 安全说明

- **只读 Keychain**：不会修改、写入或删除任何 Keychain 条目。
- **绝不打印 secret / PII**：access/refresh token、clientSecret、邮箱、姓名与 UUID 等永不出现在任何输出里。
  `--debug` 仅显示 service 名、是否有 token、token 长度、planDisplayName、subscriptionType、rateLimitTier、expiresAt。
- **不上传本机数据**：唯一的网络请求是把你自己的 access token 发给 Claude 官方 usage / profile 接口（无第三方）。
- **缓存不含 secret**：缓存文件 `~/.cache/claude-quota/cache.json` 只保存 usage 数据与
  套餐/tier，**不保存任何 token**。扩展的历史文件 `~/.cache/claude-quota/history.jsonl` 同样**只含
  非 secret 的采样数据**。
- 首次运行读取凭证时，macOS 可能弹出 Keychain 授权对话框，点「允许」即可。

## 错误处理

| 情况 | 行为 |
| --- | --- |
| 找不到任何凭证 | 提示运行官方 Claude Code 登录（`claude login`） |
| 凭证 JSON 解析失败 | 提示 service 名与 parse error |
| accessToken 缺失 | 自动模式下跳过该 service，尝试下一个 |
| 401（token 过期） | 提示需重新登录；自动模式会尝试其它账号 |
| 429（限流） | 显示 retry-after，并回退展示本地缓存（标记 stale） |
| 网络失败 | 给出清晰错误，并回退展示缓存（标记 stale） |
| Keychain 被锁 / 拒绝访问 | 提示解锁登录钥匙串并允许访问 |

## 配置

可选配置文件：`~/.config/claude-quota/config.json`
（若设置了 `XDG_CONFIG_HOME`，则为 `$XDG_CONFIG_HOME/claude-quota/config.json`）。
目前用于控制缓存：

```json
{
  "cache_enabled": true,
  "cache_ttl_secs": 60
}
```

- `cache_enabled`：缓存总开关（同时控制读与写）。设为 `false` 则完全不读也不写缓存。默认 `true`。
- `cache_ttl_secs`：缓存新鲜窗口（秒）。默认 `60`。
- **优先级**：命令行参数 > 配置文件 > 内置默认。
  - 例：`--cache-ttl 120` 覆盖配置里的 `cache_ttl_secs`。
  - `--no-cache` 只跳过**本次读取**（仍会写入新结果供下次使用）；要彻底关闭缓存请用配置 `cache_enabled: false`。
- 文件不存在 → 用默认值；文件存在但 JSON 损坏 → 告警并回退默认值。

### 命令行管理（config 子命令）

无需手动编辑文件，可用 `config` 子命令读写：

```text
claude-quota config show                      # 查看配置路径与当前生效值
claude-quota config path                      # 只打印配置文件路径
claude-quota config set cache-ttl 120         # 写入 cache_ttl_secs = 120
claude-quota config set cache-enabled false   # 写入 cache_enabled = false
```

- `set` 会**保留**文件里的其它键；取值会校验（`cache-ttl` 为非负整数秒、`cache-enabled` 为 true/false）。
- 若现有配置文件不是合法 JSON，`set` 会**拒绝写入**以免覆盖你的内容（请先修复或删除）。

## 缓存

- 路径：`~/.cache/claude-quota/cache.json`
- 默认缓存 60 秒；可用配置 `cache_ttl_secs` 或 `--cache-ttl` 调整，用配置 `cache_enabled: false` 或 `--no-cache` 跳过
- 命中新鲜缓存时不读取 Keychain、不发起网络请求
- 429 / 网络失败时，若有同一 service 的缓存则展示并标记 stale
- 缓存文件**不含任何 token**

## 说明

`/api/oauth/usage` 为 Claude Code 使用的非公开接口，其响应字段可能随版本变化。
本工具优先解析响应中的 `limits[]` 数组（账号实际限额的权威动态列表，含模型显示名与 reset 时间）；
若该数组缺失，则回退解析顶层 `five_hour` / `seven_day` / `seven_day_<model>` 键；若仍解析为空，
请用 `--json` 查看 `raw` 原始响应。

## License

[MIT](LICENSE) © 2026 Teethe
