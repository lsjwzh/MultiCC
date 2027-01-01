# 第三方组件声明（THIRD_PARTY）

本插件包内附带一个上游原生二进制，与插件自身二进制并排放在 `bin/<os>-<arch>/`：

| 组件 | 来源 | 版本 | 许可证 |
|---|---|---|---|
| `gemini-web2api`（原生服务二进制） | https://github.com/lsjwzh/gemini-web2api-go（fork 自 https://github.com/zexadev/gemini-web2api-go） | v4.37.0-multicc.1（Release 资产，sha256 校验见 `bundled-binaries.json`） | MIT |

插件进程在本地拉起该二进制处理全部业务请求（`/v1/*`、`/admin/api/*` 等）；本插件的 Rust 代码只负责拉起、监督存活、健康检查、状态汇总与 HTTP 转发。

## MIT 许可证全文

MIT License

Copyright (c) 2026 gemini-web2api-go contributors

Permission is hereby granted, free of charge, to any person obtaining a copy
of this software and associated documentation files (the "Software"), to deal
in the Software without restriction, including without limitation the rights
to use, copy, modify, merge, publish, distribute, sublicense, and/or sell
copies of the Software, and to permit persons to whom the Software is
furnished to do so, subject to the following conditions:

The above copyright notice and this permission notice shall be included in all
copies or substantial portions of the Software.

THE SOFTWARE IS PROVIDED "AS IS", WITHOUT WARRANTY OF ANY KIND, EXPRESS OR
IMPLIED, INCLUDING BUT NOT LIMITED TO THE WARRANTIES OF MERCHANTABILITY,
FITNESS FOR A PARTICULAR PURPOSE AND NONINFRINGEMENT. IN NO EVENT SHALL THE
AUTHORS OR COPYRIGHT HOLDERS BE LIABLE FOR ANY CLAIM, DAMAGES OR OTHER
LIABILITY, WHETHER IN AN ACTION OF CONTRACT, TORT OR OTHERWISE, ARISING FROM,
OUT OF OR IN CONNECTION WITH THE SOFTWARE OR THE USE OR OTHER DEALINGS IN THE
SOFTWARE.
