"""Exceptions raised by Iresiphi.

Every exception carries the full Rust diagnostic record. ``code``, ``phase``
and ``context`` are the stable interface; ``message`` (and any engine text in it)
is human detail only.
"""
import json

__all__ = [
    "IresiphiError",
    "HandleClosedError",
    "RunCancelled",
    "RunInterrupted",
]


# How many further faults the text of an error lists. A recipe can have hundreds.
_SHOWN = 20


def _place(record):
    return f" {record['subject']}" if record.get("subject") else ""


def _advice(record):
    """How to correct a fault, and apart from that how to accept it."""
    lines = []
    if record.get("remediation"):
        lines.append(f"How to fix: {record['remediation']}")
    if record.get("loosens"):
        lines.append(f"Or loosen the check: {record['loosens']}")
    return lines


def _further(record, others):
    """The lines that list `others`, with advice where it has not been given yet."""
    lines = [f"{len(others)} more fault{'' if len(others) == 1 else 's'}:"] if others else []
    given = set(_advice(record))
    for other in others[:_SHOWN]:
        lines.append(f"- {other['code']}{_place(other)}: {other['message']}")
        advice = [line for line in _advice(other) if line not in given]
        lines += [f"  {line}" for line in advice]
        given.update(advice)
    if len(others) > _SHOWN:
        lines.append(f"and {len(others) - _SHOWN} more in error.others")
    return lines


class IresiphiError(Exception):
    """A structured Iresiphi failure.

    Attributes:
        code: stable machine-readable code, such as ``MISSING_BINDING``.
        phase: where it arose (``validation``, ``binding``, ``execution``, ...).
        context: optional structured context text from Rust.
        message: human message; not a stable interface.
        remediation: how to correct the problem.
        loosens: how to accept the problem instead, if there is a way. It corrects
            nothing, so whoever reviews the recipe or policy should see it.
        others: records of the further faults found in the same recipe. None of them
            follows from another one listed.
        record: the complete diagnostic record (subject, check,
            affected_outputs, affected_count, count_status, samples,
            samples_truncated, remediation, loosens, others, values, report_id, ...).
        report_id: run ID of the report this failure belongs to, if any.
        report: the owning ``RunResult`` handle for run failures, if any. It keeps
            the manifest and diagnostics; close it when done.
    """

    def __init__(self, record, report=None, report_id=None):
        record = dict(record)
        self.record = record
        self.code = record.get("code")
        self.phase = record.get("phase")
        self.message = record.get("message")
        self.context = record.get("context")
        self.severity = record.get("severity")
        self.subject = record.get("subject")
        self.check = record.get("check")
        self.remediation = record.get("remediation")
        self.loosens = record.get("loosens")
        self.others = record.get("others") or []
        self.report = report
        self.report_id = report_id if report_id is not None else record.get("report_id")
        text = f"{self.code} [{self.phase}]{_place(record)}: {self.message}"
        # Only a policy with diagnostic_values puts values in the record.
        values = record.get("values") or []
        if values:
            shown = ", ".join(json.dumps(value, ensure_ascii=False, separators=(",", ":"), default=str) for value in values[:3])
            text += f"\nFound: {shown}{', ...' if len(values) > 3 else ''}"
        super().__init__("\n".join([text, *_advice(record), *_further(record, self.others)]))

    def __reduce__(self):
        return (type(self), (self.record, None, self.report_id))


class HandleClosedError(IresiphiError):
    """A closed ``Recipe``, ``Catalog`` or ``RunResult`` handle was used (``HANDLE_CLOSED``)."""


class RunCancelled(IresiphiError):
    """The run was cancelled through its ``CancellationToken``; ``report`` holds its report."""


class RunInterrupted(RunCancelled, KeyboardInterrupt):
    """A ``KeyboardInterrupt`` cancelled the run.

    It is both a ``KeyboardInterrupt`` (so ordinary interrupt handling still
    works) and a ``RunCancelled`` carrying the run report. If the interrupt
    arrived after the run had already finished, ``code`` is ``INTERRUPTED`` and
    ``report.status`` is the run's real terminal status: committed results are
    never revoked.
    """
