# WayPin 技术文档：隐私打码规则引擎（`redact.rs`）

## 流程

```
选区 PNG
  → tesseract TSV（词级坐标, src/ocr.rs::run_tesseract_tsv）
  → 行分组（redact.rs::group_lines）
  → 规则匹配 + 代码内边界校验 + 同行 span 去重叠
  → 词框并集 + padding（PAD_X=4, PAD_Y=3）
  → 跨命中合并（重叠 >2×PAD 视为同一处）
  → 经命令通道 `redact-apply {json}` 回 UI 线程
  → 生成 annotate::Shape（Tool::Rect, fill=true, 近黑 [0.07,0.07,0.08,1]）
```

## 规则清单（18 类）

| 规则 | 模式要点 | 边界校验 |
|---|---|---|
| 手机号 | `1[3-9]\d{9}` | 邻字符不得为 `[0-9A-Za-z]` |
| 身份证号 | `\d{17}[\dXx]` | 同上 |
| 银行卡号 | `\d{15,19}` | 同上 |
| 邮箱 | 标准 email 正则 | 无 |
| IP地址 | `\d{1,3}(\.\d{1,3}){3}` | 邻字符不得为 `[0-9.]` |
| API密钥 | `sk-[A-Za-z0-9_-]{16,}` | 无 |
| AWS密钥 | `AKIA[0-9A-Z]{16}` | Alnum |
| JWT令牌 | `eyJ…` 三段式 | 无 |
| 网址 | `https?://` 或 `www.` 开头 | 无 |
| 验证码 | (验证码\|校验码\|动态码)[:：]?\d{4,8} | 无 |
| 微信号 | (微信号\|微信\|weixin\|VX\|v信\|wx)[:：]?token | 无 |
| QQ号 | (QQ\|qq\|Q Q)[:：]?\d{5,12} | 无 |
| 订单号 | (订单号\|单号\|流水号\|快递单号)[:：]?…{6,32} | 无 |
| 密码 | (密码\|password)[:：=]\S{4,32} | 无 |
| 姓名 | (姓名\|名字)[:：]?中文 2-4 字 | 无 |
| 地址 | (地址\|住址)[:：]?非空格 6-48 字 | 无 |
| 证件号 | (身份证)[:：]?[\dXx]{6,18}（短号兜底） | 无 |
| 标签下一行 | 整行只有标签（如「姓名：」）→ 下一行整行遮挡 | — |

> ⚠️ Rust `regex` crate **不支持 lookaround**（`(?<!\d)` 直接编译失败）。数字类规则用「宽松匹配 + 匹配后检查前后字符（`Boundary::Alnum/DigitDot`）」替代；同一行内按起始位置排序去重叠（先出现的长 span 胜出，例如身份证行内银行卡规则先命中短 span 时被丢弃——实际按 span 起点排序，`身份证1101…` 中标签规则与裸数字规则共存时以起点靠前者为准）。

## 行分组与 CJK 分词

Tesseract 中文按**单字**输出词（`姓`、`名`、`:`、`张`、`三`…）。行内拼接规则：

- 两侧均为 ASCII → 插空格（保证英文/数字词边界）
- 否则直接拼接（`姓名：张三丰` 保持连续，否则正则失配）

拼接时维护 `char_word[]`（每个字符 → 所属词下标）。**不插空格时不要 push 分隔占位符**，否则字符→词映射整体错位，并集框会串到相邻行（已踩过）。

## 坐标映射

`union_box(line, char_start, char_end)`：取覆盖匹配字符区间的所有词框的并集，再加 padding。overlay 侧 `ov-autoredact` 先把选区从工作区坐标换算成图像像素（`sel_img_rect` + sx/sy），worker 返回的矩形再加选区原点 `(ox, oy)` 还原到 overlay 工作区坐标。

## 调试

```sh
WAYPIN_REDACT_DEBUG=1 RUST_LOG=info waypin redact-scan image.png
```

逐词打印 `text (x,y,w,h) conf`，用于排查漏报/误报。CLI 输出的 JSON `hits[]` 直接给出最终矩形与命中原文（`text` 字段，本地数据，注意别把含敏感原文的输出粘贴到公开场合）。

## 调参建议

- **误报多** → 收紧对应正则或提高边界要求；误报的遮挡框在 overlay 里可直接删除（Eraser / undo）。
- **漏报** → 优先检查 OCR 词输出（`WAYPIN_REDACT_DEBUG`），多数是分词/拼接问题而非正则问题。
- 设计原则：**宁多勿漏**。规则偏宽（15-19 位数字一律视为银行卡），由用户在 overlay 里做最终裁决。

## 已验证

- 单测 8 个：`cargo test redact`（规则命中/边界/合并/跨行分组/标签下一行/纯文本忽略/padding）
- e2e：合成 PII 测试图 6/6 类命中；GUI 全流程（外部窗口显示 → 截图 → Ctrl+D → 6 个遮挡 shape，坐标与静态扫描像素级对齐）

相关：[PROTOCOLS.md](PROTOCOLS.md) · [DEBUG.md](DEBUG.md)
