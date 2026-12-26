//! Random Parquet and Arrow files.
use super::*;
use arrow_array::{
    Array, ArrayRef, BooleanArray, Date32Array, Decimal128Array, Float64Array, Int64Array,
    ListArray, RecordBatch, StringArray, StructArray, TimestampNanosecondArray, UInt64Array,
    new_null_array, types::Int32Type,
};
use arrow_cast::cast;
use arrow_ipc::{
    CompressionType,
    writer::{FileWriter, IpcWriteOptions, StreamWriter},
};
use arrow_schema::{DataType, Field as ArrowField, Schema, TimeUnit};
use parquet::arrow::{ArrowWriter, arrow_writer::ArrowWriterOptions};
use parquet::basic::{Compression, ZstdLevel};
use parquet::file::properties::{WriterProperties, WriterVersion};
use std::sync::Arc;

/// How a file of columns is written.
#[derive(Clone, Copy, PartialEq)]
enum Way {
    Parquet,
    File,
    Stream,
}

fn entries(key: DataType, value: DataType) -> DataType {
    DataType::Dictionary(Box::new(key), Box::new(value))
}

/// The types that a file can give the column of a field.
fn types(name: &str) -> Vec<DataType> {
    use DataType::*;
    let zoned = |unit, zone: &str| Timestamp(unit, Some(zone.into()));
    match name {
        "id" => vec![Int64, Int32, UInt32, Utf8, entries(Int32, Utf8)],
        "name" => vec![
            Utf8,
            LargeUtf8,
            Utf8View,
            entries(Int32, Utf8),
            entries(Int16, LargeUtf8),
            Null,
        ],
        "age" => vec![
            Int64,
            Int32,
            Int16,
            Int8,
            UInt8,
            UInt16,
            UInt32,
            UInt64,
            Utf8,
            entries(Int32, Int64),
            entries(Int32, Utf8),
        ],
        "amount" => vec![
            Decimal128(10, 2),
            Decimal128(38, 4),
            Decimal64(12, 3),
            Decimal32(7, 2),
            Decimal128(5, 0),
            Int64,
            UInt64,
            Utf8,
            entries(Int32, Decimal128(9, 1)),
        ],
        "day" => vec![Date32, Utf8, entries(Int32, Utf8), entries(Int32, Date32)],
        "open" => vec![Boolean, Utf8, Null],
        "when" => vec![
            zoned(TimeUnit::Microsecond, "UTC"),
            zoned(TimeUnit::Second, "+02:00"),
            zoned(TimeUnit::Millisecond, "America/New_York"),
            zoned(TimeUnit::Nanosecond, "UTC"),
            Timestamp(TimeUnit::Microsecond, None),
            Utf8,
        ],
        _ => vec![Float64, Utf8, Struct(Default::default())],
    }
}

/// A value for each of `rows` records: `usual`, or now and then one of `odd` or of `wrong`.
fn values<T: Copy>(
    writer: &mut Writer,
    rows: usize,
    mut usual: impl FnMut(&mut Random) -> T,
    odd: &[Option<T>],
    wrong: &[Option<T>],
) -> Vec<Option<T>> {
    let value = |_| {
        if writer.wrong() && !wrong.is_empty() {
            writer.random.pick(wrong)
        } else if writer.odd() && !odd.is_empty() {
            writer.random.pick(odd)
        } else {
            Some(usual(&mut writer.random))
        }
    };
    (0..rows).map(value).collect()
}

/// Texts that say the values of the field `name`.
fn texts(writer: &mut Writer, name: &str, rows: usize) -> ArrayRef {
    let long = "é, ü and a text of more than sixteen bytes".repeat(3);
    let texts: Vec<Option<String>> = (0..rows)
        .map(|_| {
            let random = &mut writer.random;
            let (usual, odd, wrong): (String, &[&str], &[&str]) = match name {
                "name" => (
                    format!("name {}", random.below(30)),
                    &["null", "", "a\"b\\c\n", &long, "é"],
                    &[],
                ),
                "age" => (
                    random.below(100_000).to_string(),
                    &["null", "-17", "+4", "0009", "9223372036854775807"],
                    &["1.0", "a", "", " 1", "9223372036854775808"],
                ),
                "amount" => (
                    format!("{}.{:02}", random.below(5000), random.below(100)),
                    &[
                        "null",
                        "0.000",
                        "+7.10",
                        "007",
                        "-0.0",
                        "123456789012345678",
                    ],
                    &["1e3", ".5", "", "1234567890123456789.5"],
                ),
                "day" => (
                    format!("2024-0{}-1{}", 1 + random.below(9), random.below(10)),
                    &["null", "2024-02-29"],
                    &["2023-02-29", "", "1/2/24"],
                ),
                "open" => (random.pick(&["true", "false"]).into(), &["null"], &["yes"]),
                "when" => (
                    format!("2024-01-02T03:04:{}Z", 10 + random.below(50)),
                    &["null", "2024-01-02T03:04:05.120+02:00"],
                    &["x", "2024-01-02"],
                ),
                _ => ("unread".into(), &["null"], &[]),
            };
            let text = writer.pick(usual, odd, if wrong.is_empty() { odd } else { wrong });
            (text != "null").then_some(text)
        })
        .collect();
    Arc::new(StringArray::from(texts))
}

/// Integers in the range of `kind`.
fn integers(writer: &mut Writer, kind: &DataType, rows: usize) -> ArrayRef {
    let (least, most) = match kind {
        DataType::Int8 => (i8::MIN.into(), i8::MAX.into()),
        DataType::Int16 => (i16::MIN.into(), i16::MAX.into()),
        DataType::Int32 => (i32::MIN.into(), i32::MAX.into()),
        DataType::UInt8 => (0, u8::MAX.into()),
        DataType::UInt16 => (0, u16::MAX.into()),
        DataType::UInt32 => (0, u32::MAX.into()),
        DataType::UInt64 => {
            let odd = [None, Some(0), Some(i64::MAX as u64)];
            let wrong = [Some(u64::MAX), Some(1 << 63)];
            let usual = |random: &mut Random| random.below(100) as u64;
            let values = values(writer, rows, usual, &odd, &wrong);
            return Arc::new(UInt64Array::from(values));
        }
        _ => (i64::MIN, i64::MAX),
    };
    let usual = |random: &mut Random| random.below(100) as i64;
    let odd = [None, Some(least), Some(most), Some(0)];
    let all = values(writer, rows, usual, &odd, &[]);
    cast(&Int64Array::from(all), kind).unwrap()
}

/// The column of the field `name` as `kind`. A required one has a value for every record.
fn array(
    writer: &mut Writer,
    name: &str,
    kind: &DataType,
    rows: usize,
    number: &mut usize,
) -> ArrayRef {
    if name == "id" {
        let ids = (0..rows).map(|_| writer.identity(number).parse::<i64>().unwrap());
        let ids = Int64Array::from_iter_values(ids);
        let ids = cast(&ids, &DataType::Int64).unwrap();
        return match kind {
            DataType::Dictionary(..) => {
                let texts = cast(&ids, &DataType::Utf8).unwrap();
                cast(&texts, kind).unwrap()
            }
            _ => cast(&ids, kind).unwrap(),
        };
    }
    match kind {
        DataType::Null => new_null_array(kind, rows),
        DataType::Utf8 => texts(writer, name, rows),
        DataType::LargeUtf8 | DataType::Utf8View => cast(&texts(writer, name, rows), kind).unwrap(),
        DataType::Dictionary(_, value) => {
            cast(&array(writer, name, value, rows, number), kind).unwrap()
        }
        DataType::Decimal32(precision, scale)
        | DataType::Decimal64(precision, scale)
        | DataType::Decimal128(precision, scale) => {
            let most = 10i128.pow((*precision).into()) - 1;
            let odd = [None, Some(0), Some(-1), Some(most), Some(-most)];
            let odd = if *precision > 18 { &odd[..3] } else { &odd };
            let wrong = [Some(most), Some(-most), Some(10i128.pow(18))];
            let wrong = if *precision > 18 { &wrong[..] } else { &[] };
            let most = most.min(1_000_000) as usize;
            let usual = |random: &mut Random| random.below(most) as i128;
            let all = values(writer, rows, usual, odd, wrong);
            let all = Decimal128Array::from(all)
                .with_precision_and_scale(*precision, *scale)
                .unwrap();
            cast(&all, kind).unwrap()
        }
        DataType::Date32 => {
            let odd = [None, Some(-719_162), Some(2_932_896), Some(0), Some(59)];
            let wrong = [
                Some(-719_163),
                Some(2_932_897),
                Some(i32::MIN),
                Some(i32::MAX),
            ];
            let usual = |random: &mut Random| 19_000 + random.below(2000) as i32;
            Arc::new(Date32Array::from(values(writer, rows, usual, &odd, &wrong)))
        }
        DataType::Boolean => {
            let usual = |random: &mut Random| random.one_in(2);
            Arc::new(BooleanArray::from(values(
                writer,
                rows,
                usual,
                &[None],
                &[],
            )))
        }
        DataType::Timestamp(..) => {
            let second = 1_000_000_000;
            let odd = [
                None,
                Some(0),
                Some(1_704_164_645_120_034_000),
                Some(-second),
            ];
            // Neither of these is in the summer or winter time of every zone.
            let wrong = [Some(1_711_850_400 * second), Some(1_729_990_800 * second)];
            let usual =
                |random: &mut Random| (1_704_164_645 + random.below(30_000_000) as i64) * second;
            let all = values(writer, rows, usual, &odd, &wrong);
            cast(&TimestampNanosecondArray::from(all), kind).unwrap()
        }
        DataType::Float64 => Arc::new(Float64Array::from_iter_values((0..rows).map(|n| n as f64))),
        DataType::Struct(_) => {
            let list = ListArray::from_iter_primitive::<Int32Type, _, _>(
                (0..rows).map(|n| Some((0..n as i32 % 3).map(Some))),
            );
            let texts = texts(writer, name, rows);
            let field = |name: &str, array: &dyn Array| {
                Arc::new(ArrowField::new(name, array.data_type().clone(), true))
            };
            let fields = vec![
                (field("list", &list), Arc::new(list.clone()) as ArrayRef),
                (field("text", &texts), texts),
            ];
            Arc::new(StructArray::from(fields))
        }
        kind => integers(writer, kind, rows),
    }
}

/// The batches of a file with these columns.
fn batches(writer: &mut Writer, way: Way, naive: bool, number: &mut usize) -> Vec<RecordBatch> {
    let mut names = vec![
        "id", "name", "age", "unread", "amount", "day", "open", "when", "more",
    ];
    if writer.random.one_in(2) {
        let by = writer.random.below(names.len());
        names.rotate_left(by);
    }
    if writer.wrong() {
        names.pop();
    }
    let kinds = names.iter().map(|name| {
        let mut kinds = types(name);
        // A time without a zone needs one in the binding, and other times then have two.
        let of_zone = |kind: &DataType| matches!(kind, DataType::Timestamp(_, None));
        kinds.retain(|kind| writer.style.wrong < 1000 || !of_zone(kind) || naive);
        writer
            .random
            .below(kinds.len() * 2)
            .checked_sub(kinds.len())
            .map_or_else(|| kinds[0].clone(), |at| kinds[at].clone())
    });
    let kinds: Vec<_> = kinds.collect();
    let rows = writer.random.pick(&[0, 1, 3, 12, 40, 300]);
    let columns = |writer: &mut Writer, rows, number: &mut usize| {
        let named = names.iter().zip(&kinds);
        let columns = named.map(|(name, kind)| array(writer, name, kind, rows, number));
        columns.collect::<Vec<_>>()
    };
    // Only a stream can have another dictionary for every batch.
    let whole = (way != Way::Stream).then(|| columns(writer, rows, number));
    let mut batches: Vec<Vec<ArrayRef>> = Vec::new();
    let mut from = 0;
    while from < rows || batches.is_empty() {
        let len = writer.random.below(rows + 1).max(1).min(rows - from);
        batches.push(match &whole {
            Some(whole) => whole.iter().map(|array| array.slice(from, len)).collect(),
            None => columns(writer, len, number),
        });
        from += len;
    }
    let fields = names.iter().enumerate().map(|(at, name)| {
        let kind = batches[0][at].data_type().clone();
        let nulls = batches
            .iter()
            .any(|batch| batch[at].logical_null_count() > 0);
        let nullable = nulls || kind == DataType::Null || writer.random.one_in(2);
        ArrowField::new(*name, kind, nullable)
    });
    let schema = Arc::new(Schema::new(fields.collect::<Vec<_>>()));
    let batches = batches.into_iter();
    batches
        .map(|columns| RecordBatch::try_new(Arc::clone(&schema), columns).unwrap())
        .collect()
}

fn written(writer: &mut Writer, way: Way, batches: &[RecordBatch]) -> Vec<u8> {
    let schema = batches[0].schema();
    let random = &mut writer.random;
    let mut file = Vec::new();
    if way == Way::Parquet {
        let zstd = Compression::ZSTD(ZstdLevel::default());
        let compressions = [
            Compression::UNCOMPRESSED,
            Compression::SNAPPY,
            Compression::LZ4_RAW,
            zstd,
        ];
        let properties = WriterProperties::builder()
            .set_max_row_group_row_count(Some(random.pick(&[7, 50, 100, 1 << 20])))
            .set_dictionary_enabled(!random.one_in(3))
            // Texts that are not in the dictionary any more stand after it.
            .set_dictionary_page_size_limit(random.pick(&[40, 1 << 20]))
            .set_data_page_row_count_limit(random.pick(&[5, 100, 20_000]))
            .set_write_batch_size(random.pick(&[3, 1024]))
            .set_compression(random.pick(&compressions))
            .set_writer_version(
                random.pick(&[WriterVersion::PARQUET_1_0, WriterVersion::PARQUET_2_0]),
            )
            .build();
        let options = ArrowWriterOptions::new()
            .with_properties(properties)
            .with_skip_arrow_metadata(random.one_in(3));
        let mut to = ArrowWriter::try_new_with_options(&mut file, schema, options).unwrap();
        batches.iter().for_each(|batch| to.write(batch).unwrap());
        to.close().unwrap();
        return file;
    }
    let compressions = [
        None,
        Some(CompressionType::LZ4_FRAME),
        Some(CompressionType::ZSTD),
    ];
    let options = IpcWriteOptions::default()
        .try_with_compression(random.pick(&compressions))
        .unwrap();
    macro_rules! write {
        ($writer:ident) => {{
            let mut to = $writer::try_new_with_options(&mut file, &schema, options).unwrap();
            batches.iter().for_each(|batch| to.write(batch).unwrap());
            to.finish().unwrap();
        }};
    }
    match way {
        Way::File => write!(FileWriter),
        _ => write!(StreamWriter),
    }
    file
}

/// A case of random files, and whether nothing in it is odd or wrong.
pub(in crate::adapters) fn arrays_case(seed: u64) -> (ArraysCase, bool) {
    let way = [Way::Parquet, Way::File, Way::Parquet, Way::Stream][seed as usize / 4 % 4];
    let (odd, wrong) = [
        (usize::MAX, usize::MAX),
        (40, usize::MAX),
        (8, usize::MAX),
        (30, 400),
    ][seed as usize % 4];
    let mut writer = Writer {
        random: Random((seed + 1) * 7919),
        style: Style { odd, wrong },
        text: String::new(),
    };
    (0..3).for_each(|_| _ = writer.random.next());
    let mut source = flat("flat", None);
    let fields = source["projection"]["fields"].as_object_mut().unwrap();
    for field in fields.values_mut() {
        let name = field["path"].as_str().unwrap().rsplit('/').next().unwrap();
        field["path"] = format!("/{name}").into();
    }
    if writer.random.one_in(4) {
        fields.insert("again".into(), field("/age", "int64"));
    }
    let naive = writer.random.one_in(3);
    let mut number = 0;
    let files = (0..writer.random.pick(&[1, 1, 2, 3])).map(|_| {
        let batches = batches(&mut writer, way, naive, &mut number);
        let mut file = written(&mut writer, way, &batches);
        if writer.wrong() {
            let at = writer.random.below(file.len());
            match writer.random.below(3) {
                0 => file.truncate(at),
                _ => file[at] ^= 1 << writer.random.below(8),
            }
        }
        file
    });
    let case = ArraysCase {
        files: files.collect(),
        source,
        adapter: match way {
            Way::Parquet => Adapter::Parquet,
            _ => Adapter::Arrow,
        },
        settings: match naive {
            true => serde_json::json!({"timezone": "Europe/Amsterdam"}),
            false => serde_json::json!({}),
        },
    };
    (case, odd == usize::MAX)
}

pub(in crate::adapters) struct ArraysCase {
    pub(in crate::adapters) source: serde_json::Value,
    pub(in crate::adapters) adapter: Adapter,
    pub(in crate::adapters) settings: serde_json::Value,
    pub(in crate::adapters) files: Vec<Vec<u8>>,
}

/// Files in which much is wrong, and limits that some of them are beyond.
pub(in crate::adapters) fn faulty_arrays(seed: u64) -> (ArraysCase, Vec<(&'static str, usize)>) {
    let mut random = Random((seed + 1) * 15_485_863);
    (0..3).for_each(|_| _ = random.next());
    let way = random.pick(&[Way::Parquet, Way::Parquet, Way::File, Way::Stream]);
    let wrong = random.pick(&[12, 60, 400, 4000, 100_000]);
    let mut writer = Writer {
        random,
        style: Style { odd: 12, wrong },
        text: String::new(),
    };
    let mut source = flat("flat", None);
    let fields = source["projection"]["fields"].as_object_mut().unwrap();
    for field in fields.values_mut() {
        let name = field["path"].as_str().unwrap().rsplit('/').next().unwrap();
        field["path"] = format!("/{name}").into();
        if writer.random.one_in(12) {
            field["nullable"] = (field["nullable"] != true).into();
        }
        if writer.random.one_in(60) {
            let kind = ["string", "int64", "decimal", "date", "boolean", "timestamp"];
            field["data_type"]["kind"] = writer.random.pick(&kind).into();
        }
        if writer.random.one_in(200) {
            field["header"] = true.into();
        }
    }
    if writer.random.one_in(4) {
        fields.insert("again".into(), field("/age", "int64"));
    }
    if writer.random.one_in(30) {
        // An unread column of any type can be read as a text.
        fields.insert("more".into(), field("/more", "string"));
    }
    let naive = writer.random.one_in(3);
    let mut number = 0;
    let files = (0..writer.random.pick(&[1, 1, 1, 2, 3])).map(|_| {
        // What is wrong with the names is rare, or nothing else would be found.
        let batches = batches(&mut writer, way, naive, &mut number);
        let mut file = written(&mut writer, way, &batches);
        if writer.random.one_in(4) {
            for _ in 0..writer.random.pick(&[1, 1, 3]) {
                let at = writer.random.below(file.len());
                match writer.random.below(8) {
                    0 => file.truncate(at.max(1)),
                    _ => file[at] ^= 1 << writer.random.below(8),
                }
            }
        }
        file
    });
    let files: Vec<_> = files.collect();
    let random = &mut writer.random;
    let size: usize = files.iter().map(Vec::len).sum();
    let mut limits = Vec::new();
    if random.one_in(2) {
        limits.push(random.pick(&[
            ("field_bytes", 20),
            ("field_bytes", 16),
            ("field_bytes", 9),
            ("field_bytes", 4),
            ("lookup_rows", 2),
            ("lookup_rows", 20),
            ("lookup_rows", 100),
            ("engine_bytes", 100),
            ("engine_bytes", 1000),
            ("engine_bytes", 5000),
            ("engine_bytes", 20_000),
            ("engine_bytes", 100_000),
            ("batch_rows", 1),
            ("batch_rows", 7),
            ("file_bytes", size / 2),
        ]));
        if files.len() == 1 && random.one_in(8) {
            limits.push(("input_bytes", size - 1));
        }
    }
    let mut settings = match random.one_in(20) {
        true => serde_json::from_str(random.pick(&[
            r#"{"date_format":"DD"}"#,
            r#"{"date_format":"DD/MM/YYYY"}"#,
            r#"{"date_format":{"none":"DD/MM/YYYY"}}"#,
            r#"{"number_format":{"thousands":","}}"#,
            r#"{"unknown":1}"#,
        ]))
        .unwrap(),
        false => serde_json::json!({}),
    };
    if naive {
        settings["timezone"] = "Europe/Amsterdam".into();
    }
    let case = ArraysCase {
        files,
        source,
        adapter: match way {
            Way::Parquet => Adapter::Parquet,
            _ => Adapter::Arrow,
        },
        settings,
    };
    (case, limits)
}
