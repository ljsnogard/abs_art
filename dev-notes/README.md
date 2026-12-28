# dev-notes

## 问题跟踪与设计讨论（issue-first，2026-12-06 起）

本项目管理约定与工作区 `old-cantare/AGENTS.md` §0/§11 一致：

- **所有新问题、缺口、待决设计细节**：先在 [GitHub Issues](https://github.com/ljsnogard/abs_art/issues)
  开 issue，并在 issue 内讨论、定稿；issue 是问题与设计决策的唯一事实来源。
- **dev-notes 只做三件事**：① 本文件维护的 issue 索引；② 本地想法/草稿讨论；
  ③ issue 定稿后的稳定结论摘要（标注 `定稿于 #N`）。
- **不得在本目录内定稿设计决策**；与 issue 或最新代码冲突时，以两者为准。
- 交接提示词只列「必读 dev-note + 必须跟进/关闭的 issue」，不内联易过时的方案细节。

### issue 索引

（新增 issue 时在此登记；关闭的保留编号并标注状态）

- [#1](https://github.com/ljsnogard/abs_art/issues/1) MockDelay 的 check-then-register
  竞态会让已到期任务永久挂起 —— **已修复**（PR #5，
  `bugfix/mock-clock-race-and-missed-tick`，回归测试
  `delay_is_ready_when_clock_advances_before_registration_`）。
- [#2](https://github.com/ljsnogard/abs_art/issues/2) MockInterval 落后时连续补齐错过的
  周期，与 TrTime 契约不一致 —— **已修复**（PR #5，回归测试
  `interval_skips_missed_ticks_after_overshoot_`；同时对齐 smoke / tokio 文档）。
- [#3](https://github.com/ljsnogard/abs_art/issues/3) ManualClock 毫秒精度限制与
  MockInstant 扩展点文档不一致 —— **已实现**（PR #8：内部纳秒刻度、
  默认 `NanosInstant`、`MockInstant` 增加默认 `from_nanos` / `as_nanos`）。
- [#6](https://github.com/ljsnogard/abs_art/issues/6) mock_clock 的 Arc/Vec 支持传入
  `A: AllocatorClone` —— **已实现**（PR #7，同时覆盖 `MockAdvance` 与
  `Supervisor` 的 `Box`，并支持借用型分配器）。
- [#10](https://github.com/ljsnogard/abs_art/issues/10) compio 的
  `block_on_advancing` 在有任务推进时仍会提前推进虚拟时间 —— **已修复**
  （`mock-clock` 下补唤醒登记，tick 同时看本轮唤醒与跑完剩余任务；回归测试
  `productive_draining_round_does_not_advance_virtual_time`）。

---

这个文件夹用来存放开发过程中遇到的技术困难，以及记录技术决策的前因后果。

## 文件内容及规范

文件格式一律为 markdown 格式。

### 文件名规范

`[模块名]-[日期]`。其中日期时间格式为 `YYYYMMDD-hhmm`。

### 写作要求

- **以因果链为主**：写清楚「为什么这么做」，而不只是「做了什么」；
- **证据优先于推断**：涉及运行时行为的结论必须附可复现的实测命令与原始结果，
  不能只凭读源码推断；
- **及时清理过时内容**：技术决策改变后，与最终决策无关的旧讨论应当删掉，
  日志本身有版本记录，不必担心内容遗失。
