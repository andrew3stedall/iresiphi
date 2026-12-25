//! What a random recipe has besides its lines when it has a population: members, each of
//! them a recipient in a period, the records that fall in the period of each, and
//! quantities that are shared out over the members.
use super::{
    Column, Data, Field, KINDS, NEVER, NUMBERS, Place, Random, Scope, Style, Table, choose_file,
    expression, fields, final_filter, read, rows, summarise, windowed,
};
use serde_json::{Value as Json, json};

/// The parts of a recipe that come with its population.
pub(super) struct Populated {
    /// What every region has to share out in each period.
    pub(super) targets: Table,
    pub(super) population: Json,
    pub(super) relationships: Vec<Json>,
    pub(super) outputs: Vec<Json>,
}

/// The days that the periods of a custom calendar start on and end before. Some days are in
/// none of them.
const INTERVALS: [[&str; 2]; 3] = [
    ["2024-01-01", "2024-02-15"],
    ["2024-02-15", "2024-04-01"],
    ["2024-05-01", "2024-07-01"],
];

/// A calendar and some of its periods.
fn periods(random: &mut Random) -> (Json, Vec<String>) {
    let of = |count: usize, period: &dyn Fn(usize) -> String| (1..=count).map(period).collect();
    match random.below(6) {
        0 | 1 => (json!("month"), of(6, &|n| format!("2024-{n:02}"))),
        2 => (json!("quarter"), of(3, &|n| format!("2024-Q{n}"))),
        3 => (json!("day"), of(9, &|n| format!("2024-03-{n:02}"))),
        4 => {
            let calendar = json!({"week": {"start": "monday"}});
            (calendar, of(5, &|n| format!("2024-01-{:02}", 7 * n - 6)))
        }
        _ => {
            // The location of a member ends with its period, after a "=".
            let last = random.pick(&["last", "=last", "the last one, which has a long name"]);
            let names = ["first", "then", last];
            (json!("custom"), names.map(str::to_owned).into())
        }
    }
}

/// The quantities of each region in each of the periods. A custom calendar needs a record
/// for each period and no other, so there each is for one region.
fn targets(random: &mut Random, style: Style, calendar: &Json, periods: &[String]) -> Table {
    let mut of: Vec<(usize, usize)> = match calendar == "custom" {
        true => (0..periods.len()).map(|period| (period, period)).collect(),
        false => (0..5)
            .flat_map(|region| (0..periods.len()).map(move |period| (region, period)))
            .collect(),
    };
    let without = random.pick(&[NEVER, 9]);
    of.retain(|_| !random.one_in(without));
    if random.one_in(40) {
        // Then the source is refused.
        of.extend(of.first().copied());
    }
    let known = fields(&[
        ("region", "string", false),
        ("period", "string", false),
        ("starts", "date", false),
        ("ends", "date", false),
    ]);
    let mut key = |_: &mut Random, at: usize, name: &str| {
        let (region, period) = of[at];
        let [starts, ends] = INTERVALS[period % INTERVALS.len()];
        Some(Some(match name {
            "region" => format!("R{region}"),
            "period" => periods[period].clone(),
            "starts" => starts.into(),
            "ends" => ends.into(),
            _ => return None,
        }))
    };
    let all = rows(random, &known, of.len(), style, &mut key);
    let mut table = Table::new("targets", known, all);
    table.keys = 2;
    choose_file(random, &mut table);
    table
}

/// The period set of the population, some of the periods or all that the targets have.
fn period_set(random: &mut Random, calendar: &Json, periods: &[String]) -> Json {
    let mut set = json!({"field": "period", "calendar": calendar});
    let from = json!({"source": "targets", "field": "period"});
    if calendar == "custom" {
        set["from"] = from;
        set["boundaries"] = json!({"start": "starts", "end": "ends"});
    } else if random.one_in(3) {
        set["from"] = from;
    } else {
        let mut some = periods.to_vec();
        some.rotate_left(random.below(periods.len()));
        some.truncate(random.pick(&[1, 4, periods.len(), periods.len()]));
        set["values"] = json!(some);
    }
    set
}

pub(super) fn populated(random: &mut Random, style: Style, data: &Data) -> Populated {
    let (calendar, periods) = periods(random);
    let targets = targets(random, style, &calendar, &periods);
    let few = data.lines.rows.len() * periods.len() <= 3000;
    let choice = random.below(6);
    let of_lines = few && [1, 2].contains(&choice);
    // The recipients, where they have their region, and their records with a day of each.
    let (recipients, region, details, keys, day) = match choice {
        0 => (
            &data.regions,
            "region",
            &data.rates,
            ["region"; 2],
            "from_day",
        ),
        _ if of_lines => {
            let keys = ["id", "line"];
            (
                &data.lines,
                "member_rate.region",
                &data.parts,
                keys,
                "date_0",
            )
        }
        // A record may belong to one member only, and a code can have several rates.
        _ if data.by_day || random.one_in(3) => {
            let keys = ["rate_id", "int64_0"];
            (&data.rates, "region", &data.parts, keys, "date_0")
        }
        _ => (&data.rates, "region", &data.lines, ["code"; 2], "day"),
    };
    let mut population = json!({"id": "people", "recipients": recipients.id,
        "period": period_set(random, &calendar, &periods)});
    if random.one_in(3) {
        let own = Scope::own(recipients, style.extreme);
        population["filter"] = expression(random, &own, "boolean", 2);
    }

    let relationship = |id: &str, from: &str, to: &Table, keys: [&[&str]; 2], many: &str| {
        json!({"id": id, "from": from, "to": to.id, "from_keys": keys[0], "to_keys": keys[1],
            "cardinality": many})
    };
    let [from, to] = &keys;
    let mut records = relationship(
        "member_records",
        "people",
        details,
        [&[from], &[to]],
        "one_to_many",
    );
    if !random.one_in(20) {
        records["period"] = json!({"key": "period", "date": day, "calendar": calendar});
    }
    let regions = &data.regions;
    let lookup = |id: &str, from: &str, to: &Table, from_keys: &[&str], to_keys: &[&str]| {
        relationship(id, from, to, [from_keys, to_keys], "many_to_one")
    };
    let mut relationships = vec![
        records,
        lookup(
            "member_target",
            "people",
            &targets,
            &[region, "period"],
            &["region", "period"],
        ),
        lookup("member_region", "people", regions, &[region], &["region"]),
        lookup(
            "target_region",
            "targets",
            regions,
            &["region"],
            &["region"],
        ),
    ];
    if of_lines {
        let mut rate = lookup("member_rate", "people", &data.rates, &["code"], &["code"]);
        if data.by_day {
            rate["validity"] =
                json!({"date": "day", "valid_from": "from_day", "valid_to": "to_day"});
        }
        relationships.push(rate);
    }

    let mut known = recipients.fields.clone();
    known.push(Field {
        name: "period".into(),
        kind: "string",
        nullable: false,
        owned: true,
        place: Place::Record,
    });
    let people = Table::new("people", known, Vec::new());
    let records = vec![("member_records", details)];
    let mut scope = Scope {
        tables: vec![
            (Vec::new(), &people),
            (vec!["member_target"], &targets),
            (vec!["member_region"], regions),
            (vec!["member_target", "target_region"], regions),
        ],
        details: records.clone(),
        features: Vec::new(),
        owned: false,
        extreme: style.extreme,
    };
    if of_lines {
        scope.tables.push((vec!["member_rate"], &data.rates));
    }
    let own = Scope {
        details: records,
        ..Scope::own(&people, style.extreme)
    };
    let outputs = outputs(random, style, &scope, &own);
    Populated {
        targets,
        population,
        relationships,
        outputs,
    }
}

/// The members, and mostly something that reads what became of them. `own` is what they
/// have themselves.
fn outputs(random: &mut Random, style: Style, scope: &Scope<'_>, own: &Scope<'_>) -> Vec<Json> {
    let people = own.tables[0].1;
    let who = &people.fields[0];
    let count = json!({"op": "aggregate", "relationship": "member_records",
        "function": "count_records"});
    let mut columns = vec![
        Column::new("who", who.kind, true, read("people", &who.name)),
        // Summaries and windows mostly take the column of this name for their groups.
        Column::new("code", "string", true, read("people", "period")),
        Column::new("records", "int64", true, count),
    ];
    let depth = 1 + random.below(3);
    for kind in KINDS {
        let expr = expression(random, scope, kind, depth);
        columns.push(Column::new(format!("any_{kind}"), kind, false, expr));
    }
    for kind in NUMBERS {
        let expr = expression(random, own, kind, depth);
        // The first says of what type the column is.
        let first = read("people", &format!("{kind}_0"));
        let expr = json!({"op": "coalesce", "values": [first, expr]});
        columns.push(Column::new(format!("own_{kind}"), kind, true, expr));
    }
    let shares = 0..random.pick(&[0, 1, 1, 2, 3]);
    let shares = shares.map(|nth| allocation(random, style, &format!("share_{nth}"), scope));
    let shares: Vec<Json> = shares.collect();
    let mut members = json!({"id": "members", "anchor": "people",
        "columns": Column::written(&columns), "allocations": shares});
    if random.one_in(2) {
        members["complete"] = json!(["member_records"]);
    }
    if random.one_in(4) {
        members["filter"] = final_filter(random, "members");
    }
    let mut outputs = vec![members];

    let shares = shares.iter().map(|share| share["name"].as_str().unwrap());
    columns.extend(shares.map(|name| Column::new(name, "decimal", true, Json::Null)));
    let made = Table::made("members", &columns);
    if random.one_in(2) {
        let own = Column::passed_on(random, "members", &columns, 6);
        let mut summary =
            json!({"id": "of_members", "anchor": "members", "columns": Column::written(&own)});
        if !own.is_empty() {
            summarise(random, &mut summary, &own, &made);
            outputs.push(summary);
        }
    }
    if random.one_in(3) {
        let own = Column::passed_on(random, "members", &columns, 3);
        outputs.push(windowed(random, "members_windowed", &made, own).0);
    }
    outputs
}

/// An allocation of the quantity of a region, in a period or in all of them.
fn allocation(random: &mut Random, style: Style, name: &str, scope: &Scope<'_>) -> Json {
    let (via, source, mut partition) = match random.one_in(4) {
        true => ("member_region", "regions", vec!["region"]),
        false => ("member_target", "targets", vec!["region", "period"]),
    };
    let count = partition.len();
    partition.rotate_left(random.below(count));
    // A scale that is less than a quantity's is an error.
    let scales = match style.wide {
        NEVER => [3, 3, 4, 6, 12, 2],
        _ => [18, 18, 18, 20, 30, 3],
    };
    let mut allocation = json!({"name": name, "partition": partition, "via": via,
        "quantity": {"source": source, "field": random.pick(&["decimal_0", "decimal_1"])},
        "weight": weight(random, scope), "scale": random.pick(&scales),
        "residual": random.pick(&["largest_remainder", "largest_remainder", "report"])});
    if !random.one_in(6) {
        allocation["null_weight"] = "zero".into();
    }
    if !random.one_in(8) {
        allocation["unallocated"] = "report".into();
    }
    if random.one_in(3) {
        // This is Boolean whatever the expression is, which can be a null.
        let left_out = expression(random, scope, "boolean", 2);
        allocation["recipient_filter"] = json!({"op": "not", "expr": left_out});
    }
    allocation
}

/// What a member counts for. No weight may be less than zero, and most are a square, which
/// several members have.
fn weight(random: &mut Random, scope: &Scope<'_>) -> Json {
    let kind = random.pick(&NUMBERS);
    // It says of what type the weight is.
    let own = read("people", &format!("{kind}_1"));
    let depth = random.below(3);
    let mut any = || {
        let expr = expression(random, scope, kind, depth);
        json!({"op": "coalesce", "values": [expr, own]})
    };
    let square = |expr: Json| json!({"op": "multiply", "left": expr, "right": expr});
    let any = any();
    match random.below(12) {
        0 => any,
        1 => json!({"op": "literal", "value": {"kind": "int64", "value": "3"}}),
        2 | 3 => json!({"op": "aggregate", "relationship": "member_records",
            "function": "count_records"}),
        4..=7 => square(own),
        _ => square(any),
    }
}
