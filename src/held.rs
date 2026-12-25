//! The records a run holds of one source, by column. Records that the run makes itself for
//! one relationship are held as rows.
use crate::columns::{Building, Cell, NOWHERE, Table, Vector};
use crate::model::*;
use crate::record::FieldMap;
use std::borrow::Cow;
use std::sync::{Arc, OnceLock};

/// Every record the run holds of one source, in source order.
#[derive(Debug, Clone)]
pub(crate) enum HeldRows {
    Whole(Vec<Row>),
    Columns(ColumnRows),
}

/// The records of a source held by column.
#[derive(Debug, Clone)]
pub(crate) struct ColumnRows {
    table: Arc<Table>,
    /// All of them as rows, once something reads every record as one.
    whole: OnceLock<Vec<Row>>,
}

impl ColumnRows {
    pub(crate) fn new(table: Arc<Table>) -> Self {
        Self {
            table,
            whole: OnceLock::new(),
        }
    }

    fn make(&self) -> Vec<Row> {
        (0..self.table.len()).map(|at| self.table.row(at)).collect()
    }
}

impl HeldRows {
    pub(crate) fn len(&self) -> usize {
        match self {
            Self::Whole(rows) => rows.len(),
            Self::Columns(rows) => rows.table.len(),
        }
    }

    /// What the records count toward `limits.retained_bytes` together: the memory that their
    /// columns take. Rows that the run made itself are not counted.
    pub(crate) fn retained_bytes(&self) -> usize {
        self.columns().map_or(0, |table| table.held_bytes())
    }

    /// The columns of a source that is held by column.
    pub(crate) fn columns(&self) -> Option<&Arc<Table>> {
        match self {
            Self::Columns(rows) => Some(&rows.table),
            _ => None,
        }
    }

    /// The values of field `name` of every record, when they are held by column.
    pub(crate) fn vector(&self, name: &str) -> Option<Vector> {
        let column = self.columns()?.column(name)?;
        Some(Vector::of(Arc::clone(column)))
    }

    /// Record `index`.
    pub(crate) fn at(&self, index: usize) -> Held<'_> {
        match self {
            Self::Whole(rows) => Held::Whole(&rows[index]),
            Self::Columns(rows) => Held::Columns(&rows.table, index),
        }
    }

    /// Where field `name` is stored, unless each record has a map of its own.
    fn position(&self, name: &str) -> Option<usize> {
        match self {
            Self::Whole(_) => None,
            Self::Columns(rows) => rows.table.position(name),
        }
    }

    pub(crate) fn iter(&self) -> impl ExactSizeIterator<Item = Held<'_>> {
        (0..self.len()).map(|index| self.at(index))
    }

    /// The fields `names`, to read together from many records.
    pub(crate) fn fields<'n>(&self, names: impl IntoIterator<Item = &'n str>) -> Fields<'n> {
        let names: Vec<&str> = names.into_iter().collect();
        let mut stored = Vec::new();
        for (nth, name) in names.iter().enumerate() {
            stored.extend(self.position(name).map(|position| (position, nth)));
        }
        stored.sort_unstable();
        Fields {
            names,
            stored,
            period_slots: Vec::new(),
        }
    }

    /// The records of a source that is held whole. Of one held by column they are all made,
    /// so what reads a batch of records at a time makes only those.
    pub(crate) fn whole(&self) -> &[Row] {
        match self {
            Self::Whole(rows) => rows,
            Self::Columns(rows) => rows.whole.get_or_init(|| rows.make()),
        }
    }

    pub(crate) fn into_whole(self) -> Vec<Row> {
        match self {
            Self::Whole(rows) => rows,
            Self::Columns(rows) => rows.make(),
        }
    }
}

/// Every record that a lookup or check reads: a source's held rows, rows made for
/// one relationship, or a population's members derived from their recipients.
#[derive(Clone)]
pub(crate) enum HeldView<'a> {
    Borrowed(&'a HeldRows),
    Owned(HeldRows),
    Members(MemberRows<'a>),
}

/// Every member of a population, derived on demand from its eligible recipients
/// and periods without allocating a map per member.
#[derive(Clone, Copy)]
pub(crate) struct MemberRows<'a> {
    pub(crate) id: &'a Arc<str>,
    pub(crate) recipients: &'a HeldRows,
    pub(crate) eligible: &'a [usize],
    pub(crate) periods: &'a [String],
    pub(crate) field: &'a str,
    pub(crate) places: &'a MemberPlaces,
}

/// Which recipient and which period each member of a population has: positions, found once
/// for all that reads the values of every member by column.
#[derive(Debug, Default)]
pub(crate) struct MemberPlaces {
    recipients: OnceLock<Arc<Vec<u32>>>,
    periods: OnceLock<Vector>,
}

impl MemberRows<'_> {
    fn len(&self) -> usize {
        self.eligible.len() * self.periods.len()
    }

    /// The values that all members have for field `name`. `of` gives those of every record
    /// that recipients are chosen from. None when it does, and when there are more members
    /// than positions.
    pub(crate) fn vector(
        &self,
        name: &str,
        of: impl FnOnce(&HeldRows, &str) -> Option<Vector>,
    ) -> Option<Vector> {
        if self.len().max(self.recipients.len()) >= NOWHERE as usize {
            return None;
        }
        if name == self.field {
            let periods = self.places.periods.get_or_init(|| self.period_of_each());
            return Some(periods.clone());
        }
        let places = self.places.recipients.get_or_init(|| {
            let mut places = Vec::with_capacity(self.len());
            for &recipient in self.eligible {
                places.resize(places.len() + self.periods.len(), recipient as u32);
            }
            Arc::new(places)
        });
        Some(of(self.recipients, name)?.pick(places))
    }

    fn period_of_each(&self) -> Vector {
        let mut texts = Building::default();
        for period in self.periods {
            let added = texts.push(Cell::String(period));
            added.expect("a period is a short text");
        }
        let periods = 0..self.periods.len() as u32;
        let places = std::iter::repeat_n(periods, self.eligible.len()).flatten();
        Vector::through(Arc::new(texts.finish()), Arc::new(places.collect()))
    }
}

impl HeldView<'_> {
    pub(crate) fn is_borrowed(&self) -> bool {
        matches!(self, Self::Borrowed(_))
    }

    /// The records that these are, or that they are made from.
    pub(crate) fn rows(&self) -> &HeldRows {
        match self {
            Self::Borrowed(rows) => rows,
            Self::Owned(rows) => rows,
            Self::Members(members) => members.recipients,
        }
    }

    /// The values of field `name` of every record, when they are held by column.
    pub(crate) fn vector(&self, name: &str) -> Option<Vector> {
        match self {
            Self::Members(members) => members.vector(name, HeldRows::vector),
            _ => self.rows().vector(name),
        }
    }

    pub(crate) fn len(&self) -> usize {
        match self {
            Self::Borrowed(rows) => rows.len(),
            Self::Owned(rows) => rows.len(),
            Self::Members(members) => members.len(),
        }
    }

    pub(crate) fn at(&self, index: usize) -> Held<'_> {
        match self {
            Self::Borrowed(rows) => rows.at(index),
            Self::Owned(rows) => rows.at(index),
            Self::Members(members) => Held::Member(MemberRecord {
                rows: *members,
                index,
            }),
        }
    }

    pub(crate) fn iter(&self) -> impl ExactSizeIterator<Item = Held<'_>> {
        (0..self.len()).map(|index| self.at(index))
    }

    /// The fields `names`, to read together from many records.
    pub(crate) fn fields<'n>(&self, names: impl IntoIterator<Item = &'n str>) -> Fields<'n> {
        match self {
            Self::Borrowed(rows) => rows.fields(names),
            Self::Owned(rows) => rows.fields(names),
            Self::Members(members) => {
                let names: Vec<&str> = names.into_iter().collect();
                let mut stored = Vec::new();
                let mut period_slots = Vec::new();
                for (nth, name) in names.iter().enumerate() {
                    if *name == members.field {
                        period_slots.push(nth);
                    } else {
                        let position = members.recipients.position(name);
                        stored.extend(position.map(|position| (position, nth)));
                    }
                }
                stored.sort_unstable();
                Fields {
                    names,
                    stored,
                    period_slots,
                }
            }
        }
    }
}

/// Fields that are read together, in the order they were asked for.
pub(crate) struct Fields<'n> {
    names: Vec<&'n str>,
    /// For records held by column, where each field is stored and which one it is.
    stored: Vec<(usize, usize)>,
    /// Positions in `names` that read a population member's period field.
    period_slots: Vec<usize>,
}

/// The values of some fields of one record.
pub(crate) type Values<'a> = smallvec::SmallVec<[ValueRef<'a>; 4]>;

/// One held record.
#[derive(Clone, Copy)]
pub(crate) enum Held<'a> {
    Whole(&'a Row),
    /// The record at a position of a table.
    Columns(&'a Table, usize),
    Member(MemberRecord<'a>),
}

/// The values of `fields` of the record at `index` of a table.
fn column_values<'a>(table: &'a Table, index: usize, fields: &Fields<'_>) -> Values<'a> {
    let mut values = smallvec::smallvec![ValueRef::Null; fields.names.len()];
    for (position, nth) in &fields.stored {
        values[*nth] = table.columns()[*position].value(index);
    }
    values
}

impl<'a> Held<'a> {
    /// The value of field `name`, null when the record does not hold it.
    pub(crate) fn value(self, name: &str) -> ValueRef<'a> {
        match self {
            Self::Whole(row) => row.fields.get(name).map_or(ValueRef::Null, ValueRef::from),
            Self::Columns(table, index) => {
                let column = table.column(name);
                column.map_or(ValueRef::Null, |column| column.value(index))
            }
            Self::Member(member) => {
                if name == member.rows.field {
                    ValueRef::String(member.period())
                } else {
                    member.recipient().value(name)
                }
            }
        }
    }

    /// The values of `fields`, which its source gave. A field the record does not hold
    /// is null.
    pub(crate) fn values(self, fields: &Fields<'_>) -> Values<'a> {
        match self {
            Self::Whole(_) => fields.names.iter().map(|name| self.value(name)).collect(),
            Self::Columns(table, index) => column_values(table, index, fields),
            Self::Member(member) => match member.recipient() {
                Held::Whole(row) => fields
                    .names
                    .iter()
                    .map(|name| {
                        if *name == member.rows.field {
                            ValueRef::String(member.period())
                        } else {
                            row.fields.get(*name).map_or(ValueRef::Null, ValueRef::from)
                        }
                    })
                    .collect(),
                Held::Columns(table, index) => {
                    let mut values = column_values(table, index, fields);
                    for &nth in &fields.period_slots {
                        values[nth] = ValueRef::String(member.period());
                    }
                    values
                }
                Held::Member(_) => {
                    unreachable!("population recipients are sources, not populations")
                }
            },
        }
    }

    pub(crate) fn reference(self) -> SourceReference {
        match self {
            Self::Whole(row) => row.reference.clone(),
            Self::Columns(table, index) => table.places().reference(index),
            Self::Member(member) => member.reference(),
        }
    }

    /// A reference to the same file. Its location is not the record's.
    pub(crate) fn file(self) -> &'a SourceReference {
        match self {
            Self::Whole(row) => &row.reference,
            Self::Columns(table, index) => table.places().file(index),
            Self::Member(_) => unreachable!("population members are derived, not stored in a file"),
        }
    }

    pub(crate) fn location(self) -> Cow<'a, str> {
        match self {
            Self::Whole(row) => Cow::Borrowed(&row.reference.location),
            Self::Columns(table, index) => Cow::Owned(table.places().location(index)),
            Self::Member(member) => Cow::Owned(member.location()),
        }
    }

    /// The record as a row of its own.
    pub(crate) fn row(self) -> Cow<'a, Row> {
        match self {
            Self::Whole(row) => Cow::Borrowed(row),
            Self::Columns(table, index) => Cow::Owned(table.row(index)),
            Self::Member(member) => Cow::Owned(member.to_row()),
        }
    }
}

/// One member of a population, derived on demand from its recipient and period.
#[derive(Clone, Copy)]
pub(crate) struct MemberRecord<'a> {
    rows: MemberRows<'a>,
    index: usize,
}

impl<'a> MemberRecord<'a> {
    fn recipient(self) -> Held<'a> {
        let periods = self.rows.periods.len();
        self.rows
            .recipients
            .at(self.rows.eligible[self.index / periods])
    }

    fn period(self) -> &'a str {
        &self.rows.periods[self.index % self.rows.periods.len()]
    }

    fn location(self) -> String {
        let recipient = self.recipient();
        let recipient = recipient.location();
        format!("{recipient} {}={}", self.rows.field, self.period())
    }

    fn reference(self) -> SourceReference {
        let file = self.recipient().file();
        SourceReference {
            source: self.rows.id.clone(),
            binding: file.binding.clone(),
            fingerprint: file.fingerprint.clone(),
            location: self.location(),
        }
    }

    fn to_row(self) -> Row {
        let mut fields = match self.recipient().row() {
            Cow::Borrowed(row) => row.fields.clone(),
            Cow::Owned(row) => row.fields,
        };
        fields.insert(
            self.rows.field.to_owned(),
            Value::String {
                value: self.period().into(),
            },
        );
        Row {
            fields,
            reference: self.reference(),
            raw: FieldMap::new(),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::adapters::in_columns;
    use crate::record::FieldNames;

    fn row(number: usize, file: usize) -> Row {
        let names: FieldNames = Arc::new(["amount", "id", "note", "open"].map(String::from).into());
        Row {
            fields: FieldMap::from_values(
                names.clone(),
                vec![
                    Value::Decimal {
                        value: format!("{number}.50").into(),
                    },
                    Value::Int64 {
                        value: number.to_string().into(),
                    },
                    // Longer than a value holds without memory of its own.
                    Value::String {
                        value: "Ünïcödé \"quoted\" ".repeat(number % 40).into(),
                    },
                    if number % 3 == 0 {
                        Value::Null
                    } else {
                        Value::Boolean {
                            value: number % 2 == 0,
                        }
                    },
                ],
            ),
            raw: FieldMap::from_values(names, vec![serde_json::json!(number); 4]),
            reference: SourceReference {
                source: "orders".into(),
                binding: "binding".into(),
                fingerprint: format!("file {file}").into(),
                location: format!("file:{file} record:{number}"),
            },
        }
    }

    /// Over several files, a record held by column reads as the row it was made from.
    #[test]
    fn a_record_held_by_column_reads_as_the_row_it_was_made_from() {
        let rows: Vec<Row> = (0..3000)
            .map(|number| row(number, 1 + number / 1500))
            .collect();
        let held = in_columns(&rows);
        assert_eq!(held.len(), rows.len());
        for (record, row) in held.iter().zip(&rows) {
            for (name, value) in row.fields.iter() {
                assert_eq!(record.value(name).to_value(), *value);
            }
            assert_eq!(record.value("missing"), ValueRef::Null);
            // In the order asked for, with a field twice and one that is not held.
            let asked = ["open", "missing", "amount", "open"];
            let values = record.values(&held.fields(asked));
            assert!(
                values
                    .iter()
                    .copied()
                    .eq(asked.map(|name| record.value(name)))
            );
            assert_eq!(record.location(), row.reference.location);
            assert_eq!(record.reference(), row.reference);
            assert_eq!(record.row().fields, row.fields);
        }
    }

    #[test]
    fn member_view_derives_fields_and_references_from_its_recipients() {
        let whole_rows = vec![row(10, 1), row(11, 2), row(12, 2)];
        let whole = HeldRows::Whole(whole_rows.clone());
        let columns = in_columns(&whole_rows);

        let pop_id: Arc<str> = Arc::from("cust_month");
        let eligible = [0usize, 2];
        let periods = [
            "2026-01".to_string(),
            "2026-02".to_string(),
            "2026-03".to_string(),
        ];

        for recipients in [&whole, &columns] {
            let places = MemberPlaces::default();
            let view = HeldView::Members(MemberRows {
                id: &pop_id,
                recipients,
                eligible: &eligible,
                periods: &periods,
                field: "month",
                places: &places,
            });
            assert_eq!(view.len(), 6);
            let asked = ["month", "id", "missing", "note", "month"];
            let fields = view.fields(asked);
            for (index, member) in view.iter().enumerate() {
                let rec = &whole_rows[eligible[index / 3]];
                let period = &periods[index % 3];
                assert_eq!(member.value("id").to_value(), rec.fields["id"]);
                assert_eq!(member.value("note").to_value(), rec.fields["note"]);
                assert_eq!(member.value("month"), ValueRef::String(period));
                assert_eq!(member.value("missing"), ValueRef::Null);
                let values = member.values(&fields);
                assert!(
                    values
                        .iter()
                        .copied()
                        .eq(asked.map(|name| member.value(name)))
                );
                let reference = member.reference();
                assert_eq!(reference.source, pop_id);
                assert_eq!(reference.binding, rec.reference.binding);
                assert_eq!(reference.fingerprint, rec.reference.fingerprint);
                assert_eq!(
                    reference.location,
                    format!("{} month={period}", rec.reference.location)
                );
                let row = member.row();
                assert_eq!(row.fields["id"], rec.fields["id"]);
                assert_eq!(
                    row.fields["month"],
                    Value::String {
                        value: period.into()
                    }
                );
                assert_eq!(row.reference, reference);
            }
        }
        // Period shadows a recipient field of the same name.
        let same_field = HeldView::Members(MemberRows {
            id: &pop_id,
            recipients: &whole,
            eligible: &[1],
            periods: &periods,
            field: "note",
            places: &MemberPlaces::default(),
        });
        assert_eq!(same_field.at(0).value("note"), ValueRef::String("2026-01"));
        assert_eq!(
            same_field.at(0).values(&same_field.fields(["note", "id"]))[0],
            ValueRef::String("2026-01")
        );
    }
}
