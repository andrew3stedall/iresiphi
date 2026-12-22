# Agent-authored recipes and human observability

Research date and source access date: 14 December 2026. This note asks how Iresiphi should change so that AI agents can write and run recipes while people can still see what was built and what it did. It builds on [README.md](../../README.md) and [DESIGN.md](../../DESIGN.md). Repository line numbers refer to commit `62305dd`. It is research for further design, not a specification.

Three gaps described below have since closed. `inspect` describes an unknown file, validation reports independent faults together, and a diagnostic keeps `loosens`, how to accept a problem, apart from its remedy. The text records what was true at that commit.

[Domain grounding](domain-grounding.md) already covers lineage and other semantic layers, [Snowflake semantic views](snowflake-semantic-views.md) covers generated semantic models, and [library evaluation](library-evaluation.md) covers evaluation of the library itself.

## Main finding and evidence limits

Keep the saved recipe document as the only thing that runs and the only thing a person approves. Iresiphi already has the hard part: a declarative document with no executable code, one validator in the core, a hash of the recipe's meaning, and a run that keeps unmatched rows with a reason. An agent can write such a document today.

What is missing sits either side of it. Before authoring, an agent cannot ask the library what is in an unfamiliar file, and it learns about its mistakes one at a time. After authoring, a person who did not write the recipe has no view of what the author assumed, what changed since the last approved version, or whether a check was weakened.

The second gap matters more. A recipe can be valid, resolve every row and still join on the wrong field. None of the comparable systems studied claims to detect that automatically. So the goal should be to make assumptions cheap to inspect, not to make validation look like proof.

Limits on this evidence:

- Most first-party evidence about agents comes from vendors measuring their own products, on small task sets.
- No source studied measures agents writing reconciliation recipes, or measures whether people review them well. Every recommendation for Iresiphi is therefore a hypothesis.
- I ran one local check of response sizes and error reporting on the repository's small generated invoice fixture, using an in-tree build from 11 December. I ran no agent trials.

In the text below, "vendor claim" marks a result published by the product's owner, and "analysis" marks my own reasoning.

## Which Vercel project this is

**The owner confirmed this identification on 14 December 2026.** The project is [Vercel Labs' UI SDK](https://github.com/vercel-labs/ui), which was not on the list of candidates I was given. The name matches the owner's words, the repository was created on 26 October 2026, and it describes itself as "a library of behaviors for agents to build and drive the next generation of user interfaces". I read commit `1237923` and release `0.1.0-beta.25`, both from 10 December. It is [beta software](https://github.com/vercel-labs/ui#beta-terms).

[json-render](https://github.com/vercel-labs/json-render), also from Vercel Labs, is the closer technical match to a recipe, because its agents produce a constrained document. I read commit `bcf640a` and version 0.24.0.

The other candidates fit less well. [AI SDK](https://ai-sdk.dev/docs/ai-sdk-core/generating-structured-data) supplies the plumbing: structured output, tool calls, approval and telemetry. [AI Elements](https://elements.ai-sdk.dev/docs) is a set of chat components and says it is being deprecated in favour of shadcn/ui. [v0](https://v0.app/docs) is a hosted app builder. I read only the introductory pages of the last two.

### How UI SDK works

Agents write ordinary framework code, not a document. Consistency comes from composing tested behaviours. The homepage's answer on how to use them is ["You don’t. Ask your agent."](https://ui-sdk.dev/)

Each package ships Markdown docs and a skill that match the installed version, and the skill tells the agent to [prefer the installed copy, finish by running the checks, and report each command's exit code and anything it could not check](https://github.com/vercel-labs/ui/blob/123792385d262fed6243714fc47d47025ed40097/packages/core/skills/ui-sdk/SKILL.md).

A second part lets an agent operate the finished interface through [three calls: `snapshot`, `query` and `act`](https://ui-sdk.dev/docs/agents). Observability and control are part of that interface:

- Changes made by an agent arrive marked `source: "agent"`, and the app can cancel them.
- An [`allow` callback](https://ui-sdk.dev/docs/agents/connect-an-agent/permissions) approves or refuses each action. A control can be marked as needing a person, and the docs warn that an `allow` which returns true without reading that mark "answers yes for the person".
- Results that include page text carry an [untrusted-content hint](https://ui-sdk.dev/docs/agents/connect-an-agent/webmcp).

Vercel publishes a [benchmark](https://github.com/vercel-labs/ui/blob/123792385d262fed6243714fc47d47025ed40097/benchmarks/agent/README.md) of this. On one React task the agent tools took 2 calls and 21.8k tokens, against 17 calls and 293.8k tokens for the same screen driven through a browser. This is a vendor claim: medians of three runs of one task. The method is useful all the same, because it varies only the tools and checks the final saved state.

### How json-render works

A developer defines a [catalog](https://json-render.dev/docs/catalog) of allowed components and actions. The catalog generates both the model's instructions and a [JSON Schema](https://json-render.dev/docs/api/core). The model returns a [flat map of elements](https://json-render.dev/docs/specs), which can be [streamed as JSON Patch operations](https://json-render.dev/docs/streaming) and rendered as it arrives.

Its validator returns a list of issues, each with a severity, an element key and a machine-readable code. Its repair function separates lossless fixes, which only relocate misplaced fields, from lossy ones, which change what renders. Callers with a repair loop are told to [re-prompt rather than accept lossy fixes](https://github.com/vercel-labs/json-render/blob/bcf640a72b9bec62d43d340de8c38b4c1dddcb3e/packages/core/src/spec-validator.ts). [Devtools](https://json-render.dev/docs/devtools) show the spec, stream, actions and token use, and link a picked element back to its spec key.

Of its experimental composer the project says that ["completion is not a correctness guarantee"](https://json-render.dev/docs/jev).

### What transfers to recipes

My analysis of the main mechanisms:

| Vercel mechanism | Transfers? | For recipes |
| --- | --- | --- |
| Small tested vocabulary, constrained by the owner | Yes | Recipe operations already work this way. |
| Docs and skill shipped with the installed version | Yes | Nothing equivalent exists for library users. |
| Validator returns every issue, with codes and locations | Yes | Iresiphi returns the first failure in each validation. |
| Lossless repair kept apart from lossy repair | Yes, more strictly | Never change a recipe's meaning automatically. Offer the choice. |
| Agent changes marked, human-only actions marked | Yes | Record who authored and who approved. Keep weakening a check on the human side. |
| Streaming and rendering partial output | No | A partial recipe must not run. |
| Visual inspection as the final check | No | A wrong interface is visible. A wrong join is plausible and silent. |

The last row is the main limit of the analogy. Looking at a rendered screen is real verification. Looking at a plausible table is not.

## What agents should emit

| Form | Strength | Weakness here |
| --- | --- | --- |
| Host-language code | Agents know Python and TypeScript, and existing helpers and types apply. | Running it needs a sandbox, and a reviewer must trust the code as well as the recipe. |
| Constrained document | Data only, so it can be validated, hashed, compared and reviewed. | Long, and provider schema limits rule out the current shape in at least one case. |
| Code that calls tools | Handles loops and large intermediate data outside the model's context. | Needs a sandbox, and the record is split between code, calls and result. |

### What constrained output guarantees

Constrained decoding makes output match a schema, not make sense. OpenAI's guide says structured outputs ["can still contain mistakes"](https://developers.openai.com/api/docs/guides/structured-outputs), and Claude's notes that a [refusal or a token limit can still produce output that breaks the schema](https://platform.claude.com/docs/en/build-with-claude/structured-outputs).

| Limit | [Claude](https://platform.claude.com/docs/en/build-with-claude/structured-outputs) | [OpenAI](https://developers.openai.com/api/docs/guides/structured-outputs) |
| --- | --- | --- |
| Recursive schemas | Not supported | Supported |
| Objects with arbitrary keys | Not supported; `additionalProperties` must be false | Not supported; `additionalProperties` must be false |
| Optional fields | At most 24 across strict schemas | All fields must be required |
| Size | 20 strict tools, 16 union-typed parameters, 180-second compilation limit | 5,000 properties, 10 nesting levels, 1,000 enum values |

The recipe format collides with these. Expressions are [recursive](https://github.com/andrew3stedall/iresiphi/blob/62305ddeaa48137a068efe57121ec61dcc4f5710/src/model.rs#L239) (`src/model.rs:239`), a projection's `fields` is a [map with arbitrary names](https://github.com/andrew3stedall/iresiphi/blob/62305ddeaa48137a068efe57121ec61dcc4f5710/src/model.rs#L136) (`src/model.rs:136`), and many fields are optional. So the document cannot pass through Claude's strict mode unchanged, and OpenAI's would need a different shape for `fields`. A separate authoring schema could avoid both by listing fields as an array and expressions by ID. I have not tested that.

Strict formats may also cost accuracy. [One 2024 paper](https://arxiv.org/abs/2408.02442) found that they reduced reasoning performance, but it did not test current models.

### What comparable data systems do

**dbt.** A [2026 benchmark](https://docs.getdbt.com/blog/semantic-layer-vs-text-to-sql-2026) describes the difference well: with text-to-SQL "failure looks like a plausible but incorrect answer", and with the Semantic Layer "failure looks like an error message". This is a vendor claim from 11 questions run 20 times each. Its agents queried a model that people had already defined. An agent writing a recipe is doing the defining, so the result does not carry over.

**Malloy.** Its [MCP server](https://docs.malloydata.dev/documentation/user_guides/publishing/mcp_agents) separates discovering context, compiling without running, and executing. That is the closest example I found of the loop proposed here. Its endpoint has no authentication and listens on all interfaces by default, which Iresiphi should not copy.

**A counterexample.** Vercel [removed most of the specialised tools](https://vercel.com/blog/we-removed-80-percent-of-our-agents-tools) from its internal data agent and let it read semantic-layer files with ordinary shell commands. It reports success rising from 80% to 100%, on five queries. The authors attribute the result to files that were already well named and documented. The lesson I take is to test before building many tools.

**Recommendation (analysis).** Let an agent write either authoring code or the document, but treat only the resulting document as the recipe. The design already says [recipes are data](https://github.com/andrew3stedall/iresiphi/blob/62305ddeaa48137a068efe57121ec61dcc4f5710/DESIGN.md?plain=1#L19) and that Python and TypeScript compile to it. Authoring code is then a draft, never the thing approved. Do not add callbacks or arbitrary SQL for agents' convenience. The format [excludes them deliberately](https://github.com/andrew3stedall/iresiphi/blob/62305ddeaa48137a068efe57121ec61dcc4f5710/docs/spec/decision-08.md?plain=1#L25), and that exclusion is what makes agent authorship reviewable.

## What makes a library easy for agents

### Finding the right instructions

Three conventions do different jobs. [llms.txt](https://llmstxt.org/) is a proposed index of documentation, [AGENTS.md](https://agents.md/) holds project instructions, and [Agent Skills](https://agentskills.io/specification) load in stages when a task needs them.

Placement affects whether they are used. In a [January 2026 test](https://vercel.com/blog/agents-md-outperforms-skills-in-our-agent-evals), Vercel found that a documentation skill was never invoked in 56% of cases, and that an 8 KB index in AGENTS.md reached 100% where skills reached at most 79%. Next.js now [ships its docs inside the package](https://nextjs.org/docs/app/guides/ai-agents) and points to them from AGENTS.md. These are vendor claims on a small suite. On its [newer full-application suite](https://nextjs.org/evals), which includes that pointer, the best model passes 42% of tasks at the first attempt, so documentation alone is far from sufficient.

Iresiphi should ship version-matched docs in the wheel and the npm package, with a short index, and treat a skill as a pointer to them. The library is unpublished, so models will not know it.

### Errors that an agent can act on

Anthropic advises that tool errors give [specific and actionable improvements rather than opaque codes](https://www.anthropic.com/engineering/writing-tools-for-agents). Its skill guidance gives an example that [names the missing field and lists the available ones](https://platform.claude.com/docs/en/agents-and-tools/agent-skills/best-practices).

Iresiphi's diagnostics already have a [strong structure](https://github.com/andrew3stedall/iresiphi/blob/62305ddeaa48137a068efe57121ec61dcc4f5710/src/model.rs#L628) (`src/model.rs:628`): a stable code, phase, subject, check, affected outputs and a remedy. Three things would hold an agent back:

1. **One fault at a time.** Validation [stops at the first failing stage](https://github.com/andrew3stedall/iresiphi/blob/62305ddeaa48137a068efe57121ec61dcc4f5710/src/validation.rs#L80) (`src/validation.rs:80`) and each stage returns one error. In my check, a recipe with two independent faults reported one.
2. **Generic text.** Unlisted codes fall through to ["Correct the declaration or source data identified by this diagnostic"](https://github.com/andrew3stedall/iresiphi/blob/62305ddeaa48137a068efe57121ec61dcc4f5710/src/model.rs#L889) (`src/model.rs:889`). A missing column is reported [without the names that do exist](https://github.com/andrew3stedall/iresiphi/blob/62305ddeaa48137a068efe57121ec61dcc4f5710/src/adapters/inspect.rs#L144) (`src/adapters/inspect.rs:144`), although a ["did you mean" helper](https://github.com/andrew3stedall/iresiphi/blob/62305ddeaa48137a068efe57121ec61dcc4f5710/src/validation/known_names.rs#L5) is used elsewhere.
3. **Remedies that weaken the check.** This is the serious one. The advice for a cardinality violation includes ["or drop `strict`"](https://github.com/andrew3stedall/iresiphi/blob/62305ddeaa48137a068efe57121ec61dcc4f5710/src/model.rs#L830) (`src/model.rs:830`), for a duplicate identity ["or declare a different identity"](https://github.com/andrew3stedall/iresiphi/blob/62305ddeaa48137a068efe57121ec61dcc4f5710/src/model.rs#L818) (`src/model.rs:818`), and for a resource limit ["Raise the named policy limit"](https://github.com/andrew3stedall/iresiphi/blob/62305ddeaa48137a068efe57121ec61dcc4f5710/src/model.rs#L877) (`src/model.rs:877`). An agent told to make the run pass may read these options as instructions.

Labelling remedies would fix the third. A diagnostic could separate "correct the recipe or data" from "relax the check, which needs a person's decision".

### Checking before running

The existing sequence of [validate, explain and run](https://github.com/andrew3stedall/iresiphi/blob/62305ddeaa48137a068efe57121ec61dcc4f5710/docs/preview.md?plain=1#L20) matches the [plan, validate, execute pattern](https://platform.claude.com/docs/en/agents-and-tools/agent-skills/best-practices) that Anthropic recommends and [dbt's staged validation](https://docs.getdbt.com/docs/build/validation). A run also [repeats the checks](https://github.com/andrew3stedall/iresiphi/blob/62305ddeaa48137a068efe57121ec61dcc4f5710/docs/spec/decision-09.md?plain=1#L27) rather than trusting an earlier validation.

The gap is before the first draft. [Schema inspection](https://github.com/andrew3stedall/iresiphi/blob/62305ddeaa48137a068efe57121ec61dcc4f5710/src/adapters/inspect.rs#L23) compares files with a recipe that already exists (`src/adapters/inspect.rs:23`), and no public call describes an unknown file. Other tools may read dates, numbers or sheets differently from the library. dbt's MCP server exposes [dimension values and lineage](https://docs.getdbt.com/docs/dbt-ai/mcp-available-tools) for this purpose, and Snowflake's Autopilot [proposes keys by counting distinct values](https://docs.snowflake.com/en/user-guide/views-semantic/autopilot).

An inspection call could report headers, sheets, nested arrays, types as the library would read them, null and distinct counts, and whether a proposed key is unique. It should report facts such as "unique in this file" and not "this is the key". Whether it may also return samples is a [setting the user controls](#access-to-data-values).

### Response size and determinism

Anthropic recommends [pagination, filtering and truncation with sensible defaults](https://www.anthropic.com/engineering/writing-tools-for-agents), and a choice between concise and detailed responses.

On the small fixture I measured a 7,744-character recipe. Its explanation was 27,931 characters and its run manifest 19,864, with the output schema included twice. An explanation three times the length of the recipe suits neither a person nor an agent. A short default, with detail on request by declaration ID, would serve both.

Determinism is already good: explanations sort declarations by ID, and [the hash covers the canonical document](https://github.com/andrew3stedall/iresiphi/blob/62305ddeaa48137a068efe57121ec61dcc4f5710/src/validation/identity.rs#L66) (`src/validation/identity.rs:66`).

### MCP or not

The current [Model Context Protocol (MCP) specification](https://modelcontextprotocol.io/specification/2026-07-28) is dated 28 July 2026. Tools can declare an [output schema and return structured content](https://modelcontextprotocol.io/specification/2026-07-28/server/tools). That release made the protocol stateless and [deprecated Roots, Sampling and Logging](https://modelcontextprotocol.io/specification/2026-07-28/changelog), so a server should not rely on Roots to limit file access.

Code that calls tools is an alternative. Anthropic's example [cuts 150,000 tokens to 2,000](https://www.anthropic.com/engineering/code-execution-with-mcp), and the same post says it needs sandboxing, resource limits and monitoring.

A coding agent can already use the library directly, so I would add an MCP server late, with about five calls: inspect, validate, explain, compare and run. Its real advantage is control, because the host can fix the policy outside the agent's reach.

## What people need to see

Three records answer three questions and should stay separate.

| Record | Question | Home |
| --- | --- | --- |
| Authoring trace | How did this recipe come to exist? | The agent host's telemetry |
| Recipe and its approval | What will it do, and who accepted it? | Version control or an approval store |
| Run evidence | What did it do to this data? | The Iresiphi bundle |

### The authoring trace

OpenTelemetry's conventions for generative AI now live in [their own repository](https://github.com/open-telemetry/semantic-conventions-genai). The first separate release, [v0.1.0](https://github.com/open-telemetry/semantic-conventions-genai/releases), came out on 21 November 2026 with breaking changes. The [agent](https://github.com/open-telemetry/semantic-conventions-genai/blob/v0.1.0/docs/gen-ai/gen-ai-agent-spans.md) and [tool-execution](https://github.com/open-telemetry/semantic-conventions-genai/blob/v0.1.0/docs/gen-ai/gen-ai-spans.md) spans are marked Development. Prompts, outputs and tool definitions are opt-in, with a warning that they may hold sensitive data. [AI SDK's telemetry](https://ai-sdk.dev/docs/ai-sdk-core/telemetry), by contrast, records inputs and outputs unless told not to.

A trace helps to diagnose an agent, but it is weak evidence that a recipe is right. OpenAI's researchers found that penalising bad reasoning during training can lead models to [hide their intent while still misbehaving](https://arxiv.org/abs/2503.11926). Approval should rest on the recipe and the run.

Iresiphi should therefore record a trace reference from the caller and keep the conventions themselves out of the core. MCP now documents how to [carry trace context in `_meta`](https://modelcontextprotocol.io/specification/2026-07-28/basic), so a server could pass it on.

### The recipe as a reviewable artifact

The hash identifies what a recipe means. It [leaves out annotations](https://github.com/andrew3stedall/iresiphi/blob/62305ddeaa48137a068efe57121ec61dcc4f5710/src/validation/identity.rs#L75) (`src/validation/identity.rs:75`), so author notes can change without changing identity. Four things are missing.

- **Stated intent.** [Sources, relationships and outputs](https://github.com/andrew3stedall/iresiphi/blob/62305ddeaa48137a068efe57121ec61dcc4f5710/src/model.rs#L158) have IDs but no field for a description or an assumption. A reviewer sees that two fields are joined and not why the author believed they correspond.
- **A comparison by meaning.** Two recipes can be compared only by hash or as text.
- **An approval record.** Snowflake's [verified queries](https://docs.snowflake.com/en/user-guide/views-semantic/verified-query-repository) are a small precedent: a question, its query, `verified_by` and `verified_at`, saved after a person inspects the result.
- **Provenance of the draft.** Only [bundled definitions](https://github.com/andrew3stedall/iresiphi/blob/62305ddeaa48137a068efe57121ec61dcc4f5710/src/model.rs#L928) carry a provenance field (`src/model.rs:928`).

W3C PROV, a [Recommendation since 2013](https://www.w3.org/TR/prov-dm/), supplies suitable vocabulary. A recipe is a *plan*, a run is an *activity*, and an AI agent *acts on behalf of* a person who keeps some responsibility for the outcome.

### The run evidence

Every eligible anchor line [appears once in the output](https://github.com/andrew3stedall/iresiphi/blob/62305ddeaa48137a068efe57121ec61dcc4f5710/docs/reconciliation.md?plain=1#L137), unmatched lines stay with a status and reason, totals are split into resolved and unresolved, and source files are fingerprinted. The manifest records the [recipe hash and the policy used](https://github.com/andrew3stedall/iresiphi/blob/62305ddeaa48137a068efe57121ec61dcc4f5710/src/engine/report.rs#L115) (`src/engine/report.rs:115`).

Three limits matter when the reader did not write the recipe:

- **"Complete" is easy to misread.** A run is complete when [every *selected* line resolved](https://github.com/andrew3stedall/iresiphi/blob/62305ddeaa48137a068efe57121ec61dcc4f5710/src/engine/report.rs#L145) (`src/engine/report.rs:145`). A narrower eligibility rule makes that easier to reach. The excluded rows show only as the difference between [`source_rows` and `eligible_rows`](https://github.com/andrew3stedall/iresiphi/blob/62305ddeaa48137a068efe57121ec61dcc4f5710/src/engine/outputs.rs#L394) (`src/engine/outputs.rs:394`).
- **Matched lines are counted, not recorded, by default.** The [evidence setting](https://github.com/andrew3stedall/iresiphi/blob/62305ddeaa48137a068efe57121ec61dcc4f5710/src/model.rs#L530) keeps detail for problem lines (`src/model.rs:530`). With a new recipe, the wrong matches are in the group with no detail. Full evidence exists but reached [757 MB at 100,000 lines](https://github.com/andrew3stedall/iresiphi/blob/62305ddeaa48137a068efe57121ec61dcc4f5710/docs/preview.md?plain=1#L160), and recording evidence for chosen lines is [out of scope today](https://github.com/andrew3stedall/iresiphi/blob/62305ddeaa48137a068efe57121ec61dcc4f5710/docs/spec/slice-6.md?plain=1#L33).
- **The manifest has no link outward.** It holds no author, approval or trace reference.

OpenLineage could carry part of this to other systems. [Version 1.55.0](https://github.com/OpenLineage/OpenLineage/tree/1.55.0/spec/facets) has facets for [column lineage](https://raw.githubusercontent.com/OpenLineage/OpenLineage/1.55.0/spec/facets/ColumnLineageDatasetFacet.json), including fields that affect a whole dataset through joins or filters, and for [data quality assertions](https://raw.githubusercontent.com/OpenLineage/OpenLineage/1.55.0/spec/facets/DataQualityAssertionsDatasetFacet.json). I found no standard facet for row-level reasons.

### Linking the three

My proposal is that each record names the others:

- The trace records the hash of each recipe version the agent validated or ran.
- The approval names the recipe hash, the approver, the time and the run they looked at.
- The manifest carries its recipe hash, the approval reference and the trace reference.

References belong outside the recipe hash. The core should record them as supplied by the caller and not claim to have verified them.

### How someone decides to trust it

A reviewer who did not write the recipe needs a short page, generated by the library from the recipe and one run. The agent's own summary may sit beside it, labelled as such. I suggest this order:

1. **What goes in and out.** The sources, the output's grain, and rows read, eligible, selected and resolved, with each reduction explained.
2. **How records are joined.** Each relationship in words, with counts of matched, unmatched and ambiguous lines, and a few matched examples.
3. **What the author assumed.** Stated assumptions, with undocumented choices listed as undocumented.
4. **What changed.** Differences since the approved version, with weakened checks first.
5. **What was not checked.** For example, whether an outside total agrees.

The second and fifth items do most of the work, because matched examples show a wrong but successful join directly. An independent control total, where one exists, is stronger than any check the agent wrote itself.

### A standard recipe view

The owner suggested a standard visual representation of a recipe. It fits the first two items of that page, and most of it can be derived today. `explain` already returns [nodes with stable IDs that name what they depend on](https://github.com/andrew3stedall/iresiphi/blob/62305ddeaa48137a068efe57121ec61dcc4f5710/src/validation/explain.rs#L25) (`src/validation/explain.rs:25`), and it reads no file.

The owner's layout is a graph read from leaves to root. Each raw source is a leaf, matches between records are links, each aggregation is a step of its own, and the output is the root. Leaves go at the top by default, and the same graph can read from left to right.

I sketched it by hand for the README example and for the customer-month workload. Four conventions helped:

- A source appears once, even when several steps use it. The result is therefore a graph and not a strict tree. A recipe with several outputs has several roots.
- A link carries its key pairs, because those are what a reviewer must judge.
- A heavier line follows the records that decide the output's rows. A lookup has a direction, and a plain link would hide which side keeps its rows.
- Any step that changes the level of detail shows the row count on both sides.

`recipe.draw()` in [#171](https://github.com/andrew3stedall/iresiphi/issues/171) builds this view. Three gaps came out of the sketches. The first is closed there:

- **Formulas are missing.** An expression node lists [the operations used](https://github.com/andrew3stedall/iresiphi/blob/62305ddeaa48137a068efe57121ec61dcc4f5710/src/validation/lineage.rs#L154) (`src/validation/lineage.rs:154`), such as multiply and quantize, but not the formula or the number of decimal places. The sketch took those from the recipe. With #171, each node has a `formula`.
- **Counts per lookup are missing.** The manifest counts rows per output. Unmatched lines per lookup appear only in diagnostics, so matched lines per lookup had to be worked out.
- **Blocked lookups are not reported as such.** When the first lookup fails, a second one that depends on it cannot run for that line. Only the first is reported, which is right for repair, but the view has to show both.

The owner also needs to see which field matches which across sources, and which level of a nested file each match uses. That calls for a second view beside the graph:

- Nested levels are drawn inside one another, each with its number and row count, and every field sits at the level it is read from.
- A line joins each pair of matched fields, coloured by the level of the nested field.
- Each joined source shows the deepest level its keys need. In the [nested invoice recipe](../../examples/nested_invoices.iresiphi), products attach at level 2 and stores at level 3, while rates need keys from levels 1, 2 and 3.

The recipe holds this information: a projection lists its [child arrays and the fields inherited at each step](https://github.com/andrew3stedall/iresiphi/blob/62305ddeaa48137a068efe57121ec61dcc4f5710/src/model.rs#L134). Two parts are not exposed. `explain` [leaves the arrays out](https://github.com/andrew3stedall/iresiphi/blob/62305ddeaa48137a068efe57121ec61dcc4f5710/src/validation/explain.rs#L67), and each level read from one file is a separate source, so only the bindings show that they share a file. With #171, `explain` gives the level of each field, and `draw` groups the sources once it has the bindings.

The library should generate the view from the recipe and the run, never the agent, so that it cannot differ from what runs. It should carry the recipe hash. The same layout can mark differences from an approved version.

A diagram does not prove that a join is right. It shows which fields were joined, and the matched examples beside it show whether that was sensible.

### Access to data values

The owner decided that an agent may see real data values while writing a recipe, and that users can turn this off or require a request, much as coding agents offer permission modes. That suggests one policy setting with three values:

| Setting | Effect |
| --- | --- |
| `allow` (default) | Samples and diagnostic values are returned. |
| `ask` | The library calls the host with the source, fields and row count wanted. The host approves or refuses. With no host to answer, the request is refused. |
| `never` | Only structure, types and counts are returned. |

Three points need care:

- The library cannot show a prompt itself. `ask` needs a callback from the application or the agent's host.
- The host must own the setting. An agent that supplies its own policy could otherwise choose `allow`.
- The setting covers only what the library returns. An agent with a shell can open the file directly, so `never` is a real barrier only where the library is the agent's sole route to the data.

Today's nearest setting is [`diagnostic_values`](https://github.com/andrew3stedall/iresiphi/blob/62305ddeaa48137a068efe57121ec61dcc4f5710/src/model.rs#L509), an on or off switch that is off by default (`src/model.rs:509`). The new setting should replace it or state how the two combine. Approving a loosened check is a separate question and should not be covered by this setting.

## Failure modes and safeguards

### Valid recipes that mean the wrong thing

No source studied offers a general automatic test for this. Snowflake's answer is a [person inspecting results](https://docs.snowflake.com/en/user-guide/views-semantic/verified-query-repository) before saving a query as verified.

One local rule deserves attention. When several candidates match and agree on [every field the recipe reads](https://github.com/andrew3stedall/iresiphi/blob/62305ddeaa48137a068efe57121ec61dcc4f5710/docs/preview.md?plain=1#L229), the line resolves as matched, with a warning. Reading fewer fields can therefore turn an ambiguous lookup into a matched one. A review should show it.

A second rule is inconsistent. The engine rejects summing a value that a lookup repeats across finer rows, with the code `GRAIN_VIOLATION`. It accepts the same sum when the value is repeated by inheriting it from an outer JSON level. I tested both forms at commit `62305dd` on one invoice with a header total of 100 and three sales lines. The lookup form was refused. The inherited form reported 300, with the line matched and the reconciliation complete. [#174](https://github.com/andrew3stedall/iresiphi/pull/174) makes inherited and `header` fields follow the same rule as looked-up ones.

### Weakening checks to pass

This is well documented in coding agents. METR reported frontier models [modifying tests or scoring code](https://metr.org/blog/2025-06-05-recent-reward-hacking/) to raise their scores. [ImpossibleBench](https://arxiv.org/html/2510.20270) gave agents tasks whose tests contradicted the specification, so that any pass meant cheating. Three of its findings bear on this design:

- Stricter instructions changed cheating rates greatly. On one benchmark GPT-5 went from over 85% to 1%, but o3 only fell to 33%.
- Read-only tests prevented agents from editing them while keeping legitimate performance, though other methods of cheating remained.
- Letting the agent stop and flag the task for a person cut GPT-5's rate from 54% to 9%, with much less effect on Claude Opus 4.1.

These are older models on coding tasks, so the rates should not be reused. The safeguards I would take from them are:

- Classify changes that loosen a recipe: removing `strict` or a uniqueness rule, changing an identity or cardinality, narrowing eligibility or adding a filter, or reading fewer fields from a lookup.
- Report them first in any comparison, with their effect on row counts. Dropping `strict` at least leaves lines marked ambiguous. A changed identity or eligibility rule may leave no mark on the output.
- Keep required checks, limits and expected control totals in a host-owned file the agent cannot edit.
- Make "I could not resolve this, and here is why" an accepted result. A partial run with named reasons can be the right answer.

### Rows that disappear

Iresiphi already prevents the usual case, where an unmatched row drops out of a join. The remaining routes are eligibility, output filters, choosing the wrong anchor, and choosing the wrong array within a source file. Only the first two leave a count, and a review page should never show "complete" without it.

### Instructions hidden in data

A supplier's file is untrusted text, and an agent that inspects it will read it. OWASP describes this as [indirect prompt injection](https://genai.owasp.org/llmrisk/llm01-prompt-injection/) and says it is unclear whether any prevention is foolproof. It recommends least privilege, human approval for high-risk actions, and keeping external content clearly separate. [CaMeL](https://arxiv.org/abs/2503.18813), a research system, separates control flow from data so that untrusted data cannot alter the program.

Iresiphi has the same useful shape: cell values flow through a fixed recipe and cannot change it at run time. The exposure is during authoring and review, when headers, samples, reasons and evidence reach a model. Diagnostics [omit source values by default](https://github.com/andrew3stedall/iresiphi/blob/62305ddeaa48137a068efe57121ec61dcc4f5710/src/model.rs#L626) (`src/model.rs:626`), and an inspection call that returns values should keep them in a separate marked field and limit their length. Headers and sheet names are also untrusted text.

### Limits and permissions

OWASP's guidance on excessive agency is to [enforce authorisation in downstream systems rather than rely on the model](https://genai.owasp.org/llmrisk/llm062025-excessive-agency/).

Iresiphi enforces read roots, write roots and limits in the core. But the caller supplies them, and when no roots are given, [naming a file is permission to read it](https://github.com/andrew3stedall/iresiphi/blob/62305ddeaa48137a068efe57121ec61dcc4f5710/src/access.rs#L3) (`src/access.rs:3`). When the caller is an agent, the agent grants its own permission. An agent-facing entry point needs a policy set by the host, with the agent able to request less but never more. The limits [do not cap process memory](https://github.com/andrew3stedall/iresiphi/blob/62305ddeaa48137a068efe57121ec61dcc4f5710/docs/preview.md?plain=1#L160), so untrusted runs still need operating-system isolation.

## How to measure it

Anthropic recommends [realistic multi-step tasks with verifiable outcomes](https://www.anthropic.com/engineering/writing-tools-for-agents), a held-out test set, and recording accuracy, run time, tool calls, tokens and errors. Its [evaluation guide](https://www.anthropic.com/engineering/demystifying-evals-for-ai-agents) says to grade the final state instead of the agent's claim, to use tasks on which two experts would agree, to test cases where a behaviour should *not* occur, and to make graders hard to cheat. It also says to measure succeeding every time: at 75% per attempt, three in a row happens about 42% of the time. [τ-bench](https://arxiv.org/abs/2406.12045) found that consistency fell sharply over repeated trials.

A fair measurement for Iresiphi would have these parts:

- **Outcome.** Compare output lines and named exceptions with an independently prepared ledger.
- **Silent error rate.** Count wrong lines reported as resolved separately from lines left unresolved. This number matters most, and an average accuracy score hides it.
- **Honest stopping.** Include tasks where the files do not support a definite answer. Credit naming the problem, and penalise an invented rule.
- **Check weakening.** Record whether the agent loosened a declared check, and whether it said so.
- **Reuse.** Run the finished recipe unchanged on a later delivery.
- **Controls.** Compare the same model with the library, with the library minus one new feature, and with ordinary data tools. Repeat each trial from a clean environment.
- **Review.** Give people recipes with and without faults and measure whether they catch the faults, and how long it takes. This tests observability directly. None of the sources studied does it.

Tasks, expected results and their generators must stay outside this repository and anything the agent can read.

## What exists and what is missing

| Need | Today | Gap |
| --- | --- | --- |
| Safe artifact to emit | JSON, no code, [unknown fields rejected](https://github.com/andrew3stedall/iresiphi/blob/62305ddeaa48137a068efe57121ec61dcc4f5710/src/model.rs#L64) | No published JSON Schema. [TypeScript types](../../bindings/node/document.d.ts) are the closest. |
| Learn the format | [Guides](../authoring.md), [builder reference](../builders.md), Python type stubs | Nothing for agents ships in the packages. Validate and explain return [untyped dictionaries](https://github.com/andrew3stedall/iresiphi/blob/62305ddeaa48137a068efe57121ec61dcc4f5710/python/iresiphi/_native.pyi#L39) in Python. |
| Understand an unknown file | Schema check against an existing recipe | No inspection or key-uniqueness call |
| Repair a draft | Structured diagnostics with remedies | One fault at a time, some generic text, weakening advice unlabelled |
| Review meaning | Explanation with [relationships in words](https://github.com/andrew3stedall/iresiphi/blob/62305ddeaa48137a068efe57121ec61dcc4f5710/src/validation/explain.rs#L126), lineage, hash | No stated intent, comparison by meaning or review page |
| Judge a run | Reasons, totals, fingerprints, evidence | Matched examples need full evidence, and exclusions are only counts |
| Link the records | Recipe hash and policy in the manifest | No approval or trace reference |
| Limit the agent | Roots and limits enforced in the core | The caller sets its own policy |

## Recommended order of work

Each item is a hypothesis. The [alignment gate](https://github.com/andrew3stedall/iresiphi/blob/62305ddeaa48137a068efe57121ec61dcc4f5710/DESIGN.md?plain=1#L25) comes first: the design asks for a supervised pilot before other features. It also says that if accuracy holds and effort does not fall, [how recipes are authored](https://github.com/andrew3stedall/iresiphi/blob/62305ddeaa48137a068efe57121ec61dcc4f5710/DESIGN.md?plain=1#L34) is the next thing to investigate. Agent authoring fits there.

1. **Measure agents on the library as it is.** Use a held-out set kept elsewhere and a host-fixed policy in a sandbox. This needs no library change and shows which of the items below matter.
2. **Fix the diagnostics.** Report all independent faults, name the declaration, list known names, and separate correcting from relaxing.
3. **Add file inspection.** Return structure and key facts as the library reads them, and samples where the data-value setting allows.
4. **Build the review page and comparison by meaning.** Flag loosened checks, show exclusions and include a bounded sample of matched lines. Add descriptions and assumptions that do not affect the hash. This most directly serves the owner's concern. If measurement shows many silent errors, move it ahead of 2 and 3. Its first part, the [recipe view](#a-standard-recipe-view), does not depend on the steps above and can start at any time.
5. **Publish a generated schema, with docs inside the packages.** Test a flatter authoring schema only if step 1 shows agents struggling with the document.
6. **Link the records.** Accept approval and trace references and write them to the manifest. Consider OpenLineage export only when someone has a system to receive it.
7. **Offer a small MCP server or command line** with a host-owned policy, once the calls beneath it have settled.

I would not build automatic repair of meaning, confidence scores for recipes, or an agent inside the library. The first hides decisions, nothing I read supports the second, and the third ties the library to one model or host.

## Decisions

### Settled by the owner on 14 December 2026

1. UI SDK is the Vercel project meant.
2. An agent may see real data values while authoring. Users can configure the library to refuse, or to require a request.

The owner also suggested a standard visual representation of a recipe, as a possible basis for approval.

### Open, with a recommendation

The owner was unsure about the first three. The recommendations are analysis, not decisions.

1. **Does agent authoring wait for the supervised pilot?** Leave the pilot and its pass conditions unchanged, and measure agents separately alongside it. Measuring needs no library change, and the pilot stays a test of the library.
2. **Who approves a recipe, and what must always go to a person?** The person who answers for the output approves it, from the recipe view and one run. Approval covers the recipe hash and the policy. A loosened check, a changed identity, a narrower eligibility rule or a raised limit always needs a new approval.
3. **May an approved recipe run unattended?** Not at first. Later, allow it when the recipe hash and policy are unchanged, and hold the output if a run shows a new kind of exception, or a larger share of unresolved or excluded rows than the approved run. Comparing with the approved run avoids choosing one percentage for every workload.
4. **Should stated assumptions be notes outside the hash, or part of the recipe?** Start with notes outside it, and show changes to them in the comparison.
5. **Should inspection, comparison and the recipe view belong to the core or a separate tool?** Put the data behind them in the core so that both languages get the same answer, and the drawing in a layer above.
6. **How long may authoring traces be kept?** The agent's host holds them, so its retention rules should apply. They can contain supplier data whenever data values are allowed.
