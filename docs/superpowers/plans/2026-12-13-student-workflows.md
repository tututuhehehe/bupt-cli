# 学生常用命令 Implementation Plan

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development (recommended) or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** 用真实任务检验命令，在默认十条结果内先提供可信的标题、日期和正文，修复已复现的内容丢失；完成已选定的空教室路由。

**Architecture:** 既有命令负责选取来源，独立适配器提取来源特有信息。跨页面只共享确定等价的纯函数。公开请求不能携带校园身份。

**Tech Stack:** Rust 2024 / 系统 curl / 原有离线夹具与注入传输。

**Spec:** [迁移合同](../../rust-migration.md)；空教室的变更以[专门设计](../specs/2026-12-12-classrooms-design.md)为准。本轮以用户明确的“通知基本十条、真实场景驱动、不减功能”为边界。

## Global Constraints

- 保留 `bupt.v1`、原命令参数、已有字段、错误流和提交保护。通知默认十条，不自动请求逐篇正文，不新增开关，不为测评把全文、登录数据发给外部转换服务。
- 不换用户角色，实施只用临时目录、合成数据和离线传输。每项在功能 worktree 先验证基线，失败用例跑红后才修，最后执行 `cargo fmt --check`、`cargo test --locked --offline --lib` 与相关 `contract_*`，独立提交。不合并其他分支、不推送、不发布。
- 集成前按原始使用任务交叉复核，记录命令、总输出字节、有效字段、重复步骤、遗漏与来源。区分真实调用、合成输入和未知；无实际分词器时不把字节说成 token。未确认的新功能只列候选。

## Review Focus

- 首项缺日期，下一项有日期，不得串项。
- 无法解析与真实零结果可区分，不能让不相关的隐藏字段改变检索范围。
- 数学比较式或 HTML 实体经过作业核验不丢正文。
- 损坏的本地配置不能被当作匿名请求；本科请求永不回退到第三方。
- 北京时间跨日和缺列不允许产生“今天没有空教室”的假结论。

---

### Task 1: 通知检索和详情的可靠性

**Files:** `src/campus/portal.rs`，必要时 `src/campus.rs`、`src/transport/portal_scope.rs`、`tests/fixtures/contracts/campus/`、`tests/contract_campus.rs`、`docs/migration-tests/campus.md`。不改共享 HTML 扫描器和公共接口。

**Interfaces:** 保留 `parse_notice_search(html: &str, keyword: &str, count: u64) -> CliResult<Value>` 与 `parse_notice_detail(html: &str, page_url: &str) -> CliResult<NoticeDetail>`。门户实测的搜索原文结构是 `table > ul.newslist > tr > li > td > a`，该行第二个 td 位于 li 之外；详情为 `span.pmeta.pdept` 和 `span.pmeta.ptime`，含嵌套图标；正文外 `li.hide` 有附件。

- [x] 给现有测试加合成两行：首行缺日期、标题文字缩略而属性完整，第二行有日期；`assert_eq!(rows[0]["time"], "")`。兼容旧扁平模板。覆盖 `共0条`、总数正但无可解析条目、隐藏字段 value 在 name 之前且下一个 input 有干扰值、80 个四字节字符、本地非法关键词、两个详情模板与正文外附件。
- [x] `cargo test --locked --offline --lib notice` 确认新增负例因当前实现失败。
- [x] 同一个 input 内取范围；按本条结构限定日期，优先同条完整标题，保留缺部门时的空值；总数正却无有效结果报告 parse 5 而非假空。校验层支持现有 80 字符约定而不放宽目标主机、路径与其他查询参数；详情以有界的元数据节点解析，保留原模板和全页附件清单。不得靠硬编码字符距离或抓详情填列表字段。
- [x] 运行全局检查、`cargo test --locked --offline --test contract_campus`，确认默认十条、零条无请求、原错误分层。单独提交。

### Task 2: 修正作业正文和核验的 HTML 清洗

**Files:** `src/homework/text.rs`、`src/html.rs`、必要时 `src/homework/verify.rs` 的测试。不要搬整个 `f4e670f`。

**Interfaces:** 沿用 `html_to_text(value: &str) -> String`、`decode_entities(text: &str) -> String` 与 `strip_tags(html: &str) -> String`。

- [x] 测试 `assert_eq!(html_to_text("1 < 2 && 3 > 0"), "1 < 2 && 3 > 0")` 和 `assert_eq!(decode_entities("A&mdash;B"), "A—B")`，覆盖原支持的命名和数值实体、标签内带引号的大于号、未知实体、中文、核验时实际不同的表达式不得相等。
- [x] `cargo test --locked --offline --lib homework` 先看到旧行为失败。
- [x] 共享手写扫描器和实体处理，保持去标签与解码顺序、原空白策略以及提交/核验语义。只借鉴已确认的文本变化，不改 CAS、上传和网络。
- [x] 全局检查、`cargo test --locked --offline --test contract_homework` 与门户相关用例；提交并说明哪些文本行为有意改变。

### Task 3: 空教室身份路由

**Files:** `src/academics.rs`、`src/academics/public_classrooms.rs`、`src/identity.rs`（如需）、`src/cli.rs`、`src/transport.rs` 与专用传输子模块、`tests/contract_academics.rs`、本线夹具、本线帮助和设计要求的文档。该任务承担此功能的共享接线，整合者单独复查。

**Interfaces:** 保留 `run_classrooms(matches: &ArgMatches, ctx: &mut Context<'_>) -> CliResult<Outcome>`，专用组合传输实现既有 `Transport`。严格读取 `docs/superpowers/specs/2026-12-12-classrooms-design.md` 的三字段、主机、状态、矩阵与时钟约定。

- [x] 先用设计的合成样例验证 `count=14` 与第 1、3 节，补覆盖错列、全部占用、缺数据、混合推算标记、北京时间午夜；注入传输逐条断言各身份及损坏配置的请求数量、目标、头和体。本科失败不得访问第三方。替换旧的研究生拒绝断言，不能使进程测试接入公网。
- [x] 定向测试先失败，核对失败来自原身份限制或缺少的新语义。
- [x] 实现两个来源的独立取数与严格验证、双路隔离传输、帮助与相关文档。无其他参数或新缓存。保持原有本科结果，公开查询不依赖会话。
- [x] 跑全局检查和 `cargo test --locked --offline --test contract_academics`，提交供独立复核。整合另验匿名查询，不能把模拟本科当成线上验证。

### Task 4: 常用任务引导与课表查询纠错

**Files:** `src/academics.rs`、`src/{campus,identity,homework}.rs`、`tests/contract_academics.rs`、`tests/contract_lifecycle.rs`、按需 `tests/contract_identity.rs`、`使用说明.md`。不得改其他服务行为。

**Interfaces:** 保留现有命令、字段和 `status` 的计算逻辑；补清晰短帮助与 `note` 文案。当前 `week` 仍指被查的教学周。选定的 v2 缓存不得把缺失或歧义的教学周日期解释成没课。

- [x] 用真实 CLI 和合成数据锁定：裸 schedule 返回本周教学周、跨周末 --tomorrow、无课日、相互矛盾的 --today/--tomorrow/--week/--date、日历缺周和重复日；缺时间的导出仍须点名课程、不能重写文件。帮助回归断言定位关键提示而非整页快照。
- [x] 先确认冲突被忽略、损坏日期表误报无课的负例转红，避免改旧成功用例来适配实现。
- [x] 冲突选择器在读业务状态前 usage 2。日历缺周、日期空洞/重复等在可用学期读课表时返回明确引导更新的错误，保留旧文件，不扫网；完整日历无课仍成功。刷新结果也须检查周间自洽；已有坏文件导出点名错误优先。保持旧 v2 可用，不新建缓存。
- [x] 帮助用项目的现有语言风格，简明说明 schedule 默认本周与 week 含义、exams 是在校课程考试、notices 搜校内通知标题并非公开招生站、--new 按发布而非截止、馆藏/电子版按目标书 ID 查比 --with-ebook 全查省请求。status 的 note 区分本地会话估计与可否查询具体服务，避免暗示每次运行 diagnose；保留旧字段。不要增加参数或改 CLI 树。
- [x] 通过全局检查与相关 contract，记录 help 的字节开销与实际节省步骤，独立提交。
