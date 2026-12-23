# Text

[Home](../README.md) · [Expressions](README.md) · **Text**

> These functions write the recipe document. To write a recipe by hand, see [Values](../writing/values.md#text).

| Builder | Summary |
| --- | --- |
| [`trim`](#trim-upper-and-lower) | The text without white space at either end. |
| [`upper`](#trim-upper-and-lower), [`lower`](#trim-upper-and-lower) | The text in capital or small letters. |
| [`slice`](#slice) | Some characters of the text. |
| [`part`](#part) | One of the parts between separators. |
| [`replace`](#replace) | Every match replaced. |
| [`pad`](#pad) | The text filled to a length. |
| [`join_text`](#join_text) | Text values one after another. |
| [`regex_match`, `regex_extract`, `regex_replace`](#regular-expressions) | Match, extract a capture group, or replace the first regular-expression match. |

Every `expr` is a `string` expression. Any other type fails with `TYPE_MISMATCH`, so
[`cast`](arithmetic-and-precision.md#cast) it first. The result is a `string`, and null
when the input is null.

Positions and lengths count characters, which are Unicode code points. Separators and
replacements are text written in the recipe, not expressions or patterns.

---

## `trim`, `upper` and `lower`

```python
iresiphi.build.trim(expr: dict) -> dict
iresiphi.build.upper(expr: dict) -> dict
iresiphi.build.lower(expr: dict) -> dict
```

Return `{"op": "trim", "expr": expr}`, and the same with `"upper"` or `"lower"`.

`trim` removes every Unicode white space character from both ends, which includes tabs,
line ends and non-breaking spaces. `upper` and `lower` can change the number of
characters: `"ß"` in capitals is `"SS"`.

---

## `slice`

```python
iresiphi.build.slice(expr: dict, start: int, end: int | None = None) -> dict
```

Returns `{"op": "slice", "expr": expr, "start": start, "end": end}`.

The characters from `start` up to but not including `end`, as Python's `text[start:end]`.
Both count from 0, or back from the end when negative. A position outside the text is its
nearest end, so a slice never fails.

---

## `part`

```python
iresiphi.build.part(expr: dict, separator: str, index: int) -> dict
```

Returns `{"op": "part", "expr": expr, "separator": separator, "index": index}`.

As Python's `text.split(separator)[index]`, but null when there is no such part. A text
without the separator has one part, the whole text. An empty separator fails with
`INVALID_EXPRESSION`.

---

## `replace`

```python
iresiphi.build.replace(expr: dict, old: str, new: str) -> dict
```

Returns `{"op": "replace", "expr": expr, "old": old, "new": new}`.

Every `old` becomes `new`, from the start of the text on. An empty `old` fails with
`INVALID_EXPRESSION`. A result over 1 MiB fails the run with `TEXT_TOO_LONG`.

---

## `pad`

```python
iresiphi.build.pad(expr: dict, length: int, fill: str, side: str = "start") -> dict
```

Returns `{"op": "pad", "expr": expr, "length": length, "fill": fill, "side": side}`.

| Argument | Meaning |
| --- | --- |
| `length` | Characters of the result, from 1 to 1000. A longer text is unchanged. |
| `fill` | One character. |
| `side` | `"start"` puts it before the text, `"end"` after. |

---

## `join_text`

```python
iresiphi.build.join_text(*values: dict, separator: str = "") -> dict
```

Returns `{"op": "join_text", "values": [...], "separator": separator}`.

Null when any value is null. Wrap one that may be missing in
[`coalesce`](comparison-and-logic.md#coalesce). A result over 1 MiB fails the run with
`TEXT_TOO_LONG`.

---

## Regular expressions

```python
iresiphi.build.regex_match(expr: dict, pattern: str) -> dict
iresiphi.build.regex_extract(expr: dict, pattern: str, group: int = 0) -> dict
iresiphi.build.regex_replace(expr: dict, pattern: str, replacement: str) -> dict
```

- `pattern` and `replacement` are literal strings written in the recipe. Patterns are validated statically (`INVALID_REGEX` on syntax errors or patterns exceeding size limits).
- `regex_match` returns `{"op": "regex_match", "expr": expr, "pattern": pattern}` (`boolean`).
- `regex_extract` returns `{"op": "regex_extract", "expr": expr, "pattern": pattern, "group": group}` (`string`, or null when unmatched or when the capture group did not participate).
- `regex_replace` returns `{"op": "regex_replace", "expr": expr, "pattern": pattern, "replacement": replacement}` (`string`), replacing only the first match with literal text.

---

## See Also

- [Values](../writing/values.md#text): the same operations as methods, with an example that runs
- [Comparison & Logic](comparison-and-logic.md)
