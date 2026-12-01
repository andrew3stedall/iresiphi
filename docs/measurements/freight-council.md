# Freight pilot readiness

| Round | Input commit | Changes and observations |
| --- | --- | --- |
| 1 | 9cdf1ec | Fixed Python bundle walkthrough. A hosted wheel produced resolved and unresolved rows. A two-hop charge key incorrectly selected 99 instead of 50 when an intermediate alias resembled the remainder of the path. Reviewers also identified missing revision comparison and fallback evidence. |
| 2 | Round 1 follow-up | Use the complete path for scheduling, execution and spill-field retention. The new freight regression reproduced the baseline defect. Correct the partial reconciliation statement so it covers explicit fallback values. Hosted verification pending. |
| 3 | Round 2 follow-up | Retain projected literal dotted keys on streamed and spilled sources. Document key precedence. Both wheel jobs discover all Python tests. The expanded freight regression checks direct 99 and bridged 50 with held and spilled targets. |
