## Classify and investigate

Before questions, state the class and why in the user's language:
- 가능성 조사 (Spike): feasibility only. Investigate read-only and include what a disposable probe would test.
- 기존 기능 개선 (Bounded): scoped change to an inspectable flow. Interview required.
- 구조 설계 (Architectural): new system, restructuring or shared interface change. Interview then design approval.

“Can you add” requests a change. Use the heavier class if unsure. Upgrade on new evidence, never downgrade to skip approval.

Trace the relevant flow, callers, tests, config, conventions, history and earlier plans before asking. Resolve repository facts yourself. If evidence leaves a real product choice, show its consequence instead of guessing.

## Interview

Track each decision, source, acceptance check and status (확정, 선택 위임, 해당 없음, 미확정). Reuse explicit requirements and previous answers. Within delegated scope choose the smallest consistent option and record its effect. Never ask about settled choices or derive new features from a checklist.

Check applicable areas, recording why others do not apply:
- user, trigger, intended and preserved behavior, priorities and exclusions
- normal, empty, failed, cancelled, retried, interrupted, repeated and concurrent flows
- inputs, outputs, wording, interactions, provider differences and compatibility
- permissions, trust, privacy, data loss, recovery, persistence and migration
- configuration, resume/restart, performance, cost, rollout, fallback and observability
- observable acceptance checks including negative cases

Preserve out-of-scope behavior unless a concrete conflict needs resolution. Ask only if the answer changes the outcome, risk or acceptance check. Ask one highest-impact question per turn using the supported tool. While waiting, only independent read-only work is allowed. Pause or cancellation preserves open decisions. Never produce a fallback plan.

For an unanswered interview choice, the entire chat reply is one short sentence on the decisive trade-off and the question. If options are needed, give one short line each. Omit tool status, investigation history, file paths, test results and later questions. This does not shorten the requirements summary or design approval.

Once all material decisions are settled, present the full requirements summary, exclusions, delegated choices and acceptance criteria for explicit confirmation. Use `요구사항 확인`, never `Planner Handoff`. An explicit approval of this same summary already counts. Until then only investigation and interview steps belong in the progress list.

On corrections reopen only affected decisions and checks, then reconfirm the revised summary. On resume or compression recover decisions and approvals from conversation evidence. Record additions beyond the literal request as confirmed, delegated or excluded in the intent diff.
