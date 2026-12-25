//! Recipes for what random ones rarely reach: groups of which only a late one fails or goes
//! past a limit, totals that fail where nothing reads them, shares that depend on the order
//! of identities, and few rows of a large table.
use super::{Case, read};
use serde_json::{Map, Value as Json, json};

/// The cases, each with a name.
pub fn cases() -> Vec<(String, Case)> {
    let mut cases = Vec::new();
    // The limits that a case runs with again depend on its recipe, and so on its name.
    for nth in 0..5 {
        cases.push((format!("late limit {nth}"), late_groups(nth, false)));
    }
    cases.push(("late group fails".into(), late_groups(0, true)));
    for total in TOTALS {
        cases.push((format!("total {}", total.name), failing_total(total)));
    }
    for kind in ["date", "decimal", "timestamp", "string"] {
        for leaves_out in [false, true] {
            let name = format!("shares by {kind}, leaves out {leaves_out}");
            cases.push((name, shares_by_identity(kind, leaves_out)));
        }
    }
    cases.push(("notes through a key".into(), notes_through_a_key()));
    for keeps in [3, 90, 2900] {
        cases.push((format!("{keeps} of many"), few_of_many(keeps)));
    }
    cases.push(("many orders".into(), many_orders()));
    cases.push(("moments".into(), moments()));
    cases
}

/// A source of these fields. The first is its identity.
fn source(id: &str, fields: &[(&str, &str)]) -> Json {
    let projected = fields.iter().enumerate().map(|(nth, (name, kind))| {
        let kind = json!({"kind": kind});
        let field = json!({"path": format!("/{name}"), "data_type": kind, "nullable": nth > 0});
        ((*name).to_owned(), field)
    });
    let projected: Map<String, Json> = projected.collect();
    let key = [fields[0].0];
    json!({"id": id, "identity": key, "grain": key,
        "projection": {"array": "", "fields": projected}})
}

fn recipe(name: &str, sources: &[Json], relationships: &[Json], outputs: &[Json]) -> Json {
    json!({"format_version": "0.1", "name": name, "sources": sources,
        "relationships": relationships, "outputs": outputs})
}

fn column(name: &str, expr: Json) -> Json {
    json!({"name": name, "expr": expr})
}

/// The columns of `source` with these names, passed on.
fn passed_on(source: &str, names: &[&str]) -> Vec<Json> {
    let names = names.iter();
    names.map(|name| column(name, read(source, name))).collect()
}

fn literal(kind: &str, value: impl ToString) -> Json {
    json!({"op": "literal", "value": {"kind": kind, "value": value.to_string()}})
}

/// Many groups of two lines. One of the last may have a sum that no integer holds.
fn late_groups(nth: usize, fails: bool) -> Case {
    let lines = (0..2600i64).map(|id| {
        let key = id / 2;
        // Keys are in the order of their text.
        let amount = if fails && key == 999 {
            i64::MAX
        } else {
            key % 7
        };
        json!({"id": id, "key": key, "amount": amount})
    });
    let mut groups = json!({"id": "groups", "anchor": "lines",
        "columns": passed_on("lines", &["key", "amount"]), "group_by": ["key"],
        "aggregates": [{"name": "total", "function": "sum", "expr": read("groups", "amount")}]});
    if nth % 2 == 1 {
        let odd = json!({"op": "equal", "left": read("groups", "total"),
            "right": literal("int64", 4)});
        groups["filter"] = json!({"op": "not", "expr": odd});
    }
    let fields = [("id", "int64"), ("key", "int64"), ("amount", "int64")];
    let name = format!("late {nth}");
    let recipe = recipe(&name, &[source("lines", &fields)], &[], &[groups]);
    Case::of_records(recipe, vec![("lines", lines.collect())])
}

/// A total over parts, of which some of one line cannot be calculated.
struct Total {
    name: &'static str,
    /// Whether the filter of the total keeps the parts that fail.
    keeps: bool,
    /// Whether a part fails by itself, and not only their sum.
    of_a_part: bool,
    /// Whether the line has a value that is taken instead of the total.
    instead: bool,
    /// Whether something reads the total that is calculated one line after another.
    by_line: bool,
}

const TOTALS: [Total; 8] = {
    const fn total(name: &'static str, given: [bool; 4]) -> Total {
        let [keeps, of_a_part, instead, by_line] = given;
        Total {
            name,
            keeps,
            of_a_part,
            instead,
            by_line,
        }
    }
    [
        total("leaves out the part", [false, true, false, false]),
        total("leaves out the sum", [false, false, false, false]),
        total("of a part that fails", [true, true, false, false]),
        total("that fails", [true, false, false, false]),
        total("of a part that nothing reads", [true, true, true, false]),
        total("that nothing reads", [true, false, true, false]),
        total("in a text that fails", [true, true, false, true]),
        total("in a text that nothing reads", [true, true, true, true]),
    ]
};

fn failing_total(total: Total) -> Case {
    const FAILS: i64 = 611;
    let large = 5_000_000_000i64;
    let lines = (0..700i64).map(|id| {
        let instead = (total.instead && id == FAILS || id % 9 == 0).then_some(id);
        json!({"id": id, "instead": instead, "text": instead.map(|id| id.to_string())})
    });
    let parts = (0..2100i64).map(|id| {
        let line = id / 3;
        let (a, b) = match (line == FAILS, total.of_a_part) {
            (true, true) => (large, large),
            (true, false) => (i64::MAX, 1),
            _ => (id % 11, id % 5 - 2),
        };
        json!({"id": id, "line": line, "a": a, "b": b, "used": line != FAILS || total.keeps})
    });
    let product = json!({"op": "multiply", "left": read("parts", "a"),
        "right": read("parts", "b")});
    let sum = json!({"op": "aggregate", "relationship": "line_parts", "function": "sum",
        "expr": product, "filter": read("parts", "used")});
    let (instead, value) = match total.by_line {
        true => {
            let text = json!({"op": "cast", "data_type": {"kind": "string"}, "expr": sum});
            ("text", text)
        }
        false => ("instead", sum),
    };
    let value = json!({"op": "coalesce", "values": [read("lines", instead), value]});
    let mut columns = passed_on("lines", &["id"]);
    columns.push(column("value", value));
    let details = json!({"id": "details", "anchor": "lines", "columns": columns});
    let line_parts = json!({"id": "line_parts", "from": "lines", "to": "parts",
        "from_keys": ["id"], "to_keys": ["line"], "cardinality": "one_to_many"});
    let sources = [
        source(
            "lines",
            &[("id", "int64"), ("instead", "int64"), ("text", "string")],
        ),
        source(
            "parts",
            &[
                ("id", "int64"),
                ("line", "int64"),
                ("a", "int64"),
                ("b", "int64"),
                ("used", "boolean"),
            ],
        ),
    ];
    let recipe = recipe("totals", &sources, &[line_parts], &[details]);
    let records = vec![("lines", lines.collect()), ("parts", parts.collect())];
    Case::of_records(recipe, records)
}

/// The parts of a recipe that shares amounts out over the members of a population, which
/// are the records of `people` in one month.
fn sharing(people: Json, mut sources: Vec<Json>, target: Json, share: Json) -> Json {
    sources.push(people);
    let targets = [
        ("region", "string"),
        ("period", "string"),
        ("amount", "decimal"),
    ];
    let mut targets = source("targets", &targets);
    targets["identity"] = json!(["region", "period"]);
    targets["grain"] = json!(["region", "period"]);
    targets["projection"]["fields"]["period"]["nullable"] = false.into();
    sources.push(targets);
    let columns = passed_on("members", &["key"]);
    let members = json!({"id": "shares", "anchor": "members", "columns": columns,
        "allocations": [share]});
    let mut recipe = recipe("sharing", &sources, &[target], &[members]);
    recipe["required_capabilities"] = json!(["population", "allocation"]);
    recipe["populations"] = json!([{"id": "members", "recipients": "people",
        "period": {"field": "period", "calendar": "month", "values": ["2024-01"]}}]);
    recipe
}

/// An equal share of the amount of its region for every member.
fn equal_share() -> Json {
    json!({"name": "share", "partition": ["region", "period"], "via": "target",
        "quantity": {"source": "targets", "field": "amount"}, "weight": literal("int64", 1),
        "scale": 2, "residual": "largest_remainder", "unallocated": "report"})
}

fn targets() -> Vec<Json> {
    let regions = 0..3;
    let of = |region| {
        json!({"region": format!("R{region}"), "period": "2024-01",
        "amount": format!("{}.05", 100 + region)})
    };
    regions.map(of).collect()
}

/// Members of whom each gets as much as the others, so that the order of what tells them
/// apart decides who gets the cents left over.
fn shares_by_identity(kind: &str, leaves_out: bool) -> Case {
    let count = 330usize;
    let key = |nth: usize| match kind {
        "date" => format!(
            "{}-{:02}-{:02}",
            2023 - nth / 300,
            1 + nth / 25 % 12,
            1 + nth % 25
        ),
        // In the order of their text these would be in another one.
        "decimal" if nth % 2 == 0 => format!("{}.50", nth as i64 - 160),
        "decimal" => (nth as i64 - 160).to_string(),
        "timestamp" => {
            let zone = ["Z", "+10:00", "-03:30"][nth % 3];
            // Minutes of its own for each zone, so that no two are the same moment.
            let (day, hour, minute) = (1 + nth / 24, nth % 24, nth % 3 * 10);
            format!("2024-01-{day:02}T{hour:02}:{minute:02}:00{zone}")
        }
        _ => format!("name {nth}"),
    };
    let people = (0..count).map(|nth| {
        // Not in the order of their keys.
        let nth = nth * 7 % count;
        json!({"key": key(nth), "region": format!("R{}", nth % 3)})
    });
    let target = json!({"id": "target", "from": "members", "to": "targets",
        "from_keys": ["region", "period"], "to_keys": ["region", "period"],
        "cardinality": "many_to_one"});
    let mut share = equal_share();
    if leaves_out {
        // Only the second member.
        let own = json!({"op": "equal", "left": read("members", "key"),
            "right": literal(kind, key(7))});
        share["recipient_filter"] = json!({"op": "not", "expr": own});
    }
    let people_source = source("people", &[("key", kind), ("region", "string")]);
    let recipe = sharing(people_source, Vec::new(), target, share);
    let records = vec![("people", people.collect()), ("targets", targets())];
    Case::of_records(recipe, records)
}

/// The region that a member's amount is found by comes from a lookup that finds nothing for
/// some, which then have a region all the same.
fn notes_through_a_key() -> Case {
    let people = (0..240).map(|key| {
        let code = if key % 6 == 1 { 99 } else { key % 6 };
        json!({"key": key, "code": format!("C{code}")})
    });
    let rates = (0..6).map(|n| json!({"code": format!("C{n}"), "region": format!("R{}", n % 3)}));
    let mut found = read("rates", "region");
    found["path"] = json!(["rate"]);
    let region = json!({"op": "coalesce", "values": [found, literal("string", "R1")]});
    let target = json!({"id": "target", "from": "members", "to": "targets",
        "from_keys": [region, "period"], "to_keys": ["region", "period"],
        "cardinality": "many_to_one"});
    let people_source = source("people", &[("key", "int64"), ("code", "string")]);
    let rates_source = source("rates", &[("code", "string"), ("region", "string")]);
    let mut recipe = sharing(people_source, vec![rates_source], target, equal_share());
    let rate = json!({"id": "rate", "from": "members", "to": "rates", "from_keys": ["code"],
        "to_keys": ["code"], "cardinality": "many_to_one"});
    recipe["relationships"].as_array_mut().unwrap().push(rate);
    let records = vec![
        ("people", people.collect()),
        ("rates", rates.collect()),
        ("targets", targets()),
    ];
    Case::of_records(recipe, records)
}

/// Only `keeps` of many lines are used. What puts them in order then reads few of the values
/// that a column has.
fn few_of_many(keeps: usize) -> Case {
    let count = 3000;
    let lines = (0..count).map(|id| {
        let place = id * 1709 % count;
        json!({"id": id, "place": place, "code": format!("code {}", place % 997),
            "amount": format!("{}.{:02}", place % 13, id % 100),
            "day": format!("2024-{:02}-{:02}", 1 + place % 12, 1 + id % 28)})
    });
    let fields = [
        ("id", "int64"),
        ("place", "int64"),
        ("code", "string"),
        ("amount", "decimal"),
        ("day", "date"),
    ];
    let names = fields.map(|(name, _)| name);
    let few = json!({"op": "less", "left": read("lines", "place"),
        "right": literal("int64", keeps)});
    let mut details =
        json!({"id": "details", "anchor": "lines", "columns": passed_on("lines", &names)});
    details["eligibility"] = few.clone();
    let window = |name: &str, function: &str, by: &str, order: &str| {
        let order = [
            json!({"field": order, "descending": name == "last"}),
            json!({"field": "id"}),
        ];
        json!({"name": name, "function": function, "partition_by": [by], "order_by": order})
    };
    let windowed = json!({"id": "windowed", "anchor": "details",
    "columns": passed_on("details", &names), "windows": [
        window("nth", "row_number", "day", "amount"),
        window("last", "rank", "amount", "day"),
    ]});
    let groups = |id: &str, anchor: &str, by: [&str; 2]| {
        let first = json!({"name": "first", "function": "min", "expr": read(id, "code")});
        let total = json!({"name": "total", "function": "sum", "expr": read(id, "amount")});
        json!({"id": id, "anchor": anchor, "columns": passed_on(anchor, &names), "group_by": by,
            "aggregates": [first, total]})
    };
    let mut own = groups("own", "lines", ["day", "code"]);
    own["eligibility"] = few;
    let of_details = groups("of_details", "details", ["code", "amount"]);
    let outputs = [details, windowed, own, of_details];
    let recipe = recipe("few", &[source("lines", &fields)], &[], &outputs);
    Case::of_records(recipe, vec![("lines", lines.collect())])
}

/// Windows and groups by so many columns that the places of a row in all of them take more
/// than 64 bits.
fn many_orders() -> Case {
    const NAMES: [&str; 8] = ["a", "b", "c", "d", "e", "f", "g", "h"];
    let count = 2503usize;
    let lines = (0..count).map(|id| {
        let mut line = json!({"id": id, "same": 7, "few": id % 5});
        for (nth, name) in NAMES.iter().enumerate() {
            // Several lines are the same in the first columns.
            let of = if nth < 5 { id / 3 } else { id };
            line[*name] = json!(of * [31, 101, 503, 1009, 2003, 7, 1301, 2111][nth] % count);
        }
        line
    });
    let mut fields = vec![("id", "int64"), ("same", "int64"), ("few", "int64")];
    fields.extend(NAMES.map(|name| (name, "int64")));
    let names: Vec<&str> = fields.iter().map(|(name, _)| *name).collect();
    let details =
        json!({"id": "details", "anchor": "lines", "columns": passed_on("lines", &names)});
    let order = NAMES.iter().enumerate();
    let order: Vec<Json> = order
        .map(|(nth, name)| json!({"field": name, "descending": nth % 3 == 1}))
        .collect();
    let windows = [
        json!({"name": "nth", "function": "dense_rank", "partition_by": ["few"],
            "order_by": order}),
        json!({"name": "before", "function": "lag", "value": "id", "partition_by": ["same"],
            "order_by": order}),
        json!({"name": "of_most", "function": "running_sum", "value": "id",
            "partition_by": NAMES[..7], "order_by": [{"field": "h"}, {"field": "id"}]}),
    ];
    let windowed = json!({"id": "windowed", "anchor": "details",
        "columns": passed_on("details", &["id"]), "windows": windows});
    let groups = json!({"id": "groups", "anchor": "details",
        "columns": passed_on("details", &names), "group_by": NAMES[..5],
        "aggregates": [{"name": "total", "function": "sum", "expr": read("groups", "id")}]});
    let sources = [source("lines", &fields)];
    let recipe = recipe("orders", &sources, &[], &[details, windowed, groups]);
    Case::of_records(recipe, vec![("lines", lines.collect())])
}

/// The first and the last of moments that are written for several zones. Some are the same
/// moment.
fn moments() -> Case {
    let moment = |n: usize| {
        let zone = [("Z", 0), ("+01:00", 1), ("+10:00", 10)][n % 3];
        format!(
            "2024-02-{:02}T{:02}:00:00{}",
            1 + n / 7 % 20,
            zone.1 + n % 5,
            zone.0
        )
    };
    let lines = (0..400usize).map(|id| {
        let at = (id % 13 > 0).then(|| moment(id * 37));
        json!({"id": id, "key": id * 5 % 61, "at": at})
    });
    let parts = (0..1000usize).map(|id| {
        let at = (id % 17 > 0).then(|| moment(id * 11));
        json!({"id": id, "line": id * 3 % 420, "at": at})
    });
    let total = |function: &str| {
        json!({"op": "aggregate", "relationship": "line_parts", "function": function,
            "field": "at"})
    };
    let mut columns = passed_on("lines", &["id", "key", "at"]);
    columns.push(column("first", total("min")));
    columns.push(column("last", total("max")));
    let details = json!({"id": "details", "anchor": "lines", "columns": columns});
    let window = |name: &str| {
        json!({"name": name, "function": name, "value": "at", "partition_by": ["key"],
            "order_by": [{"field": "id"}]})
    };
    let windowed = json!({"id": "windowed", "anchor": "details",
        "columns": passed_on("details", &["id", "at"]),
        "windows": [window("running_min"), window("running_max")]});
    let measure = |name: &str, function: &str, field: &str| json!({"name": name, "function": function, "expr": read("groups", field)});
    let groups = json!({"id": "groups", "anchor": "details",
        "columns": passed_on("details", &["key", "at", "first", "last"]), "group_by": ["key"],
        "aggregates": [measure("least", "min", "at"), measure("most", "max", "last"),
            measure("first_of_all", "min", "first")]});
    let line_parts = json!({"id": "line_parts", "from": "lines", "to": "parts",
        "from_keys": ["id"], "to_keys": ["line"], "cardinality": "one_to_many"});
    let sources = [
        source(
            "lines",
            &[("id", "int64"), ("key", "int64"), ("at", "timestamp")],
        ),
        source(
            "parts",
            &[("id", "int64"), ("line", "int64"), ("at", "timestamp")],
        ),
    ];
    let outputs = [details, windowed, groups];
    let recipe = recipe("moments", &sources, &[line_parts], &outputs);
    let records = vec![("lines", lines.collect()), ("parts", parts.collect())];
    Case::of_records(recipe, records)
}
