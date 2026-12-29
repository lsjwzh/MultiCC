# 内置 AI 执行器的本机线路

在「运行配置」中选择「内置 AI 执行器」，再从「线路」选择本机已配置的 OpenCode Go、OpenCode Zen 或 Command Code。留空时仍跟随 AI 助手。只有显式选线或手动添加到自动线路池时才会使用这些账号。套餐是否允许外部调用由厂商决定。

| 线路 | 命令行 `--provider` | 读取位置 |
| --- | --- | --- |
| OpenCode Go | `builtin-opencode-go` | `OPENCODE_API_KEY`、OpenCode 活跃凭证、`auth.json`、`opencode.json` 或 `opencode.jsonc` |
| OpenCode Zen | `builtin-opencode` | 同上，按 OpenCode 集成 ID 区分 |
| Command Code | `builtin-commandcode` | `COMMAND_CODE_API_KEY`、`CMD_API_KEY` 或 `~/.commandcode/auth.json` |
| MultiCC 托管账号 | 对应官方线路 ID 后加 `-<账号 ID>` | MultiCC 本机账号库 |
| OpenCode 自定义源 | `builtin-oc-<源 ID>` | OpenCode 的 `provider` 配置 |
| Command Code 自定义源 | `builtin-cc-<源 ID>` | `~/.commandcode/providers.json` 的 `provider` 配置 |

自定义源需要明确的协议、独立的 API Key 和 HTTPS 地址，回环地址也支持 HTTP。不会展开配置中的环境变量或文件占位符。官方线路只使用厂商固定地址。内置执行器不会把读取到的密钥复制到 MultiCC 的 Provider 配置。

内置终端只支持固定线路。已选线路失效时，请重新选择。若 OpenCode 凭证数据库被锁定或损坏，执行器会暂停使用依赖该数据库的账号及自定义源，以免误用旧凭证或将官方密钥发送给其他服务。已有 MultiCC Provider 与本机源 ID 重名时，优先使用已有 Provider。

命令行可用 `./multicc agent --provider builtin-opencode-go --model deepseek-v4.1-flash -p '检查当前目录的项目结构'`。Command Code 模型 ID 中的厂商前缀应保留，例如 `deepseek/deepseek-v4.1-flash`。

模型列表来自 [OpenCode Go](https://opencode.ai/inference/go/v1/models)、[OpenCode Zen](https://opencode.ai/inference/v1/models) 和 [Command Code](https://api.commandcode.ai/provider/v1/models) 的公开目录。查询内置执行器线路时，服务端会在后台更新超过一小时的目录缓存，首次读取可使用随包目录。只展示支持 Messages、Responses 或 Chat Completions 的模型。目录表示接口兼容性，各账号的实际模型权限和计费以厂商为准。
