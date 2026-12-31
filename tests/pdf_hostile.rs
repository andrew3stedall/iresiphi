//! PDF files that are made to use up memory or time, that are damaged or that are encrypted. Each
//! has to end soon with an error that says what is wrong, and that has none of the text.
#![cfg(feature = "pdf")]
#[path = "support/pdf.rs"]
mod support;
use iresiphi::{Cancellation, RunPhase, model::*};
use std::io::Write;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, mpsc};
use std::time::{Duration, Instant};
use support::*;

/// What the streams of a small read may unpack to.
const ROOM: usize = 128 << 10;
const PAGES: &str = "RESOURCE_LIMIT: PDF page count exceeds limits.pdf_pages";
const TABLES: &str = "RESOURCE_LIMIT: PDF stream bytes exceed limits.pdf_stream_bytes";
const BYTES: &str = "RESOURCE_LIMIT: page 1: PDF stream bytes exceed limits.pdf_stream_bytes";
const TOKENS: &str = "RESOURCE_LIMIT: page 1: PDF text tokens exceed limits.pdf_tokens";
const FORM: &str = "INVALID_PDF: page 1: a form on the page is damaged or cyclic";
const CONTENT: &str = "INVALID_PDF: page 1: the content of the page cannot be decoded";
const DAMAGED: &str = "INVALID_PDF: the tables of the PDF are damaged";
const ENCRYPTED: &str = "UNSUPPORTED_OPERATION: the PDF is encrypted";
const SECRET: &str = "Zanzibar";

type Said = std::result::Result<Vec<String>, String>;

/// The words of `bytes`, or what is wrong. Fails when that takes long.
fn read_with(bytes: Vec<u8>, set: impl FnOnce(&mut Limits)) -> Said {
    let mut case = Case::new(&bytes);
    case.policy.diagnostic_values = true;
    set(&mut case.policy.limits);
    let (send, receive) = mpsc::channel();
    std::thread::spawn(move || {
        let said = case.read();
        let said = said.map_err(|error| format!("{}: {}", error.code, error.message));
        send.send(said.map(|rows| texts(&rows).into_iter().map(str::to_owned).collect()))
    });
    let said: Said = receive
        .recv_timeout(Duration::from_secs(20))
        .expect("the read ends soon");
    if let Err(message) = &said {
        assert!(!message.contains(SECRET), "{message}");
    }
    said
}

fn read(bytes: Vec<u8>) -> Said {
    read_with(bytes, |_| ())
}

/// Read with little room for streams.
fn read_small(bytes: Vec<u8>) -> Said {
    read_with(bytes, |limits| limits.pdf_stream_bytes = Some(ROOM))
}

fn words(words: &[&str]) -> Said {
    Ok(words.iter().map(|word| (*word).to_owned()).collect())
}

fn wrong(message: &str) -> Said {
    Err(message.to_owned())
}

fn as_text(bytes: &[u8]) -> String {
    bytes.iter().map(|byte| *byte as char).collect()
}

fn as_bytes(text: &str) -> Vec<u8> {
    text.chars().map(|char| char as u8).collect()
}

/// `text` with a zlib header around it, or as the bare data.
fn deflated(text: &str, header: bool) -> String {
    let out = Vec::new();
    let level = flate2::Compression::best();
    let text = as_bytes(text);
    as_text(&match header {
        true => {
            let mut encoder = flate2::write::ZlibEncoder::new(out, level);
            encoder.write_all(&text).unwrap();
            encoder.finish().unwrap()
        }
        false => {
            let mut encoder = flate2::write::DeflateEncoder::new(out, level);
            encoder.write_all(&text).unwrap();
            encoder.finish().unwrap()
        }
    })
}

fn flate(dict: &str, text: &str) -> String {
    stream(&format!("/Filter/FlateDecode{dict}"), &deflated(text, true))
}

fn blank(bytes: usize) -> String {
    " ".repeat(bytes)
}

/// At least `count` spaces in LZW, as the longest texts that its table has.
fn blank_in_lzw(count: usize) -> String {
    let mut bits = Vec::new();
    let mut put = |code: usize, entries: usize| {
        let width = match entries + 1 {
            2048.. => 12,
            1024.. => 11,
            512.. => 10,
            _ => 9,
        };
        bits.extend((0..width).rev().map(|bit| code >> bit & 1 == 1));
    };
    put(32, 258);
    let (mut written, mut code) = (1, 258);
    while written < count {
        // Each is the one that is added next, which is one longer, until the table is full.
        put(code, code);
        written += code - 256;
        code = (code + 1).min(4095);
    }
    put(257, code);
    let bytes = bits.chunks(8).map(|bits| {
        let byte = bits.iter().fold(0, |byte, bit| byte << 1 | u8::from(*bit));
        byte << (8 - bits.len())
    });
    as_text(&bytes.collect::<Vec<_>>())
}

fn in_ascii85(text: &str) -> String {
    let mut out = String::new();
    for four in as_bytes(text).chunks(4) {
        let mut all = [0; 4];
        all[..four.len()].copy_from_slice(four);
        let mut value = u32::from_be_bytes(all);
        let mut digits = [0; 5];
        for digit in digits.iter_mut().rev() {
            *digit = (value % 85) as u8 + b'!';
            value /= 85;
        }
        out.extend(digits[..=four.len()].iter().map(|digit| *digit as char));
    }
    out + "~>"
}

/// One page with this stream as its content and these entries of its resources.
fn drawing(content: String, resources: &str, more: &[String]) -> Vec<u8> {
    let mut objects = vec![
        "<</Type/Catalog/Pages 2 0 R>>".to_owned(),
        "<</Type/Pages/Kids[3 0 R]/Count 1/MediaBox[0 0 612 792]>>".to_owned(),
        format!("<</Type/Page/Parent 2 0 R/Contents 4 0 R/Resources<<{resources}>>>>"),
        content,
    ];
    objects.extend_from_slice(more);
    file(&objects)
}

fn helvetica() -> String {
    format!("/Font<<{HELVETICA}>>")
}

/// One page with this content.
fn content(content: String) -> Vec<u8> {
    drawing(content, &helvetica(), &[])
}

/// A form that is as large as the page.
fn form(entries: &str, content: &str) -> String {
    stream(
        &format!("/Type/XObject/Subtype/Form/BBox[0 0 612 792]{entries}"),
        content,
    )
}

/// One page that draws the first of `more` as `X`, and then shows a word.
fn drawn(more: &[String]) -> Vec<u8> {
    let after = format!("/X Do {}", at(72, 72, "after"));
    let resources = format!("/XObject<</X 5 0 R>>{}", helvetica());
    drawing(stream("", &after), &resources, more)
}

/// Where an object is: at its own place, or in an object stream at an index.
enum Place {
    Own(String),
    Within(usize, usize),
}

/// A document whose table is a stream too, with `more` entries in its dictionary, and
/// `repeated` rows more than it has objects.
fn with_table(objects: Vec<(usize, Place)>, more: &str, repeated: usize) -> Vec<u8> {
    let mut out = b"%PDF-1.7\n".to_vec();
    let (mut rows, mut index) = (Vec::new(), String::new());
    let mut row = |kind: u8, place: usize, at: usize| {
        rows.push(kind);
        rows.extend((place as u32).to_be_bytes());
        rows.extend((at as u32).to_be_bytes());
    };
    for (number, place) in objects {
        index += &format!("{number} 1 ");
        match place {
            Place::Own(object) => {
                row(1, out.len(), 0);
                out.extend(as_bytes(&format!("{number} 0 obj\n{object}\nendobj\n")));
            }
            Place::Within(stream, at) => row(2, stream, at),
        }
    }
    index += &format!("1000000 {repeated}");
    (0..repeated).for_each(|_| row(1, 9, 0));
    let table = out.len();
    let entries = format!("/Type/XRef/W[1 4 4]/Size 9/Root 1 0 R/Index[{index}]{more}");
    let object = flate(&entries, &as_text(&rows));
    let end = format!("9999999 0 obj\n{object}\nendobj\nstartxref\n{table}\n%%EOF");
    out.extend(as_bytes(&end));
    out
}

/// The objects of a page that says hello.
fn hello() -> Vec<(usize, Place)> {
    let page = format!(
        "<</Type/Page/Parent 2 0 R/Contents 4 0 R/Resources<<{}>>>>",
        helvetica()
    );
    let pages = "<</Type/Pages/Kids[3 0 R]/Count 1/MediaBox[0 0 612 792]>>";
    let objects = [
        "<</Type/Catalog/Pages 2 0 R>>".to_owned(),
        pages.to_owned(),
        page,
        stream("", &at(72, 72, "hello")),
    ];
    let objects = objects.into_iter().enumerate();
    objects.map(|(at, one)| (at + 1, Place::Own(one))).collect()
}

fn hello_and(more: Vec<(usize, Place)>) -> Vec<(usize, Place)> {
    hello().into_iter().chain(more).collect()
}

/// Where the last table of a file is said to be.
fn last_start(bytes: &[u8]) -> usize {
    let mut parts = bytes.windows(9);
    parts.rposition(|part| part == b"startxref").unwrap()
}

/// Replace a text that is in `bytes` once.
fn replaced(bytes: Vec<u8>, from: &str, to: &str) -> Vec<u8> {
    let text = as_text(&bytes);
    assert_eq!(text.matches(from).count(), 1);
    as_bytes(&text.replace(from, to))
}

#[test]
fn unset_limits_are_not_written_down() {
    let limits = serde_json::to_value(Limits::default()).unwrap();
    let names = limits.as_object().unwrap().keys();
    assert!(names.into_iter().all(|name| !name.starts_with("pdf_")));
    let set: Limits =
        serde_json::from_str(r#"{"pdf_pages":0,"pdf_stream_bytes":1,"pdf_tokens":2}"#).unwrap();
    assert_eq!(
        [set.pdf_pages(), set.pdf_stream_bytes(), set.pdf_tokens()],
        [0, 1, 2]
    );
    let unset = Limits::default();
    assert_eq!(
        [
            unset.pdf_pages(),
            unset.pdf_stream_bytes(),
            unset.pdf_tokens()
        ],
        [100_000, 256 << 20, 250_000]
    );
}

#[test]
fn a_file_has_at_most_as_many_pages_as_the_limit() {
    let one = at(72, 72, "one");
    let three = || pages(HELVETICA, &[("", one.as_str()); 3], &[]);
    let most = |pages| move |limits: &mut Limits| limits.pdf_pages = Some(pages);
    assert_eq!(read_with(three(), most(3)), words(&["one"; 3]));
    assert_eq!(read_with(three(), most(2)), wrong(PAGES));
    assert_eq!(read_with(three(), most(0)), wrong(PAGES));
}

#[test]
fn a_small_file_cannot_list_more_pages_than_the_limit() {
    // Each page is four bytes here, and hundreds of times that once it is read.
    let kids = "<<>>".repeat(200_000);
    let root = "<</Type/Catalog/Pages 2 0 R>>".to_owned();
    let inline = file(&[root.clone(), format!("<</Type/Pages/Kids[{kids}]>>")]);
    assert_eq!(read(inline.clone()), wrong(PAGES));
    // Also when the table has to be made again.
    let table = last_start(&inline);
    let lost = [&inline[..table], b"startxref\n99999999\n%%EOF"].concat();
    assert_eq!(read(lost), wrong(PAGES));
    // Also when the first page is missing, which has the library go on with the others.
    let gap = file(&[root.clone(), format!("<</Type/Pages/Kids[77 0 R {kids}]>>")]);
    let said = read(gap).unwrap_err();
    assert!(said.ends_with("because pages of it are missing"), "{said}");
    // Lists that share one with as many pages as there are lists.
    let lists: String = (4..404).map(|list| format!("{list} 0 R ")).collect();
    let mut objects = vec![
        root,
        format!("<</Type/Pages/Kids[{lists}]>>"),
        format!("[{}]", "<<>>".repeat(400)),
    ];
    objects.extend((0..400).map(|_| "<</Type/Pages/Kids 3 0 R>>".to_owned()));
    assert_eq!(read(file(&objects)), wrong(PAGES));
}

#[test]
fn unpacked_content_is_within_the_limit() {
    // Up to the last byte.
    let blanks = |bytes| drawing(flate("", &blank(bytes)), "", &[]);
    let fits = blanks(ROOM);
    assert_eq!(read_small(fits), words(&[]));
    let over = blanks(ROOM + 1);
    assert_eq!(read_small(over), wrong(BYTES));
    // Also in parts, with the space between them.
    let parts = |bytes: usize| {
        let content = "[5 0 R 6 0 R]".to_owned();
        let half = |size| flate("", &blank(size));
        drawing(content, "", &[half(ROOM / 2), half(bytes - ROOM / 2)])
    };
    assert_eq!(read_small(parts(ROOM - 2)), words(&[]));
    assert_eq!(read_small(parts(ROOM - 1)), wrong(BYTES));
}

#[test]
fn every_way_to_pack_content_has_the_limit() {
    let hello = at(72, 72, "hello");
    let large = format!("{hello}{}", blank(16 * ROOM));
    let small = format!("{hello}{}", blank(1000));
    let twice = |text: &str| deflated(&deflated(text, true), true);
    let runs = |text: &str| {
        let rest = text.len() - hello.len();
        let head = format!("{}{hello}", (hello.len() - 1) as u8 as char);
        head + &"\u{81} ".repeat(rest / 128) + "\u{80}"
    };
    let hex = |text: &str| text.bytes().map(|byte| format!("{byte:02x}")).collect();
    type Packed<'a> = (&'a str, Box<dyn Fn(&str) -> String + 'a>);
    let ways: [Packed<'_>; 11] = [
        ("/Filter/FlateDecode", Box::new(|text| deflated(text, true))),
        (
            "/Filter/FlateDecode",
            Box::new(|text| deflated(text, false)),
        ),
        ("/Filter[/Fl/FlateDecode]", Box::new(twice)),
        ("/F/Fl", Box::new(|text| deflated(text, true))),
        ("/Filter/RunLengthDecode", Box::new(runs)),
        ("/Filter[/RL]", Box::new(runs)),
        (
            "/Filter[/ASCII85Decode/FlateDecode]",
            Box::new(|text| in_ascii85(&deflated(text, true))),
        ),
        (
            "/Filter[/A85/Fl]/DecodeParms[null<</Predictor 1>>]",
            Box::new(|text| in_ascii85(&deflated(text, true))),
        ),
        ("/Filter/ASCIIHexDecode", Box::new(hex)),
        (
            "/#46ilter%a remark\n/#46lateDecode",
            Box::new(|text| deflated(text, true)),
        ),
        ("/Filter/Unknown", Box::new(|text| text.to_owned())),
    ];
    for (dict, pack) in ways {
        let packed = |text| content(stream(dict, &pack(text)));
        assert_eq!(read_small(packed(&small)), words(&["hello"]), "{dict}");
        assert_eq!(read_small(packed(&large)), wrong(BYTES), "{dict}");
    }
    // An example that Adobe gives.
    let example = "\u{80}\u{b}\u{60}\u{50}\u{22}\u{c}\u{c}\u{85}\u{1}";
    let page = content(stream("/Filter/LZWDecode", example));
    assert_eq!(read_small(page), words(&[]));
    let lzw = |count| content(stream("/Filter/LZWDecode", &blank_in_lzw(count)));
    assert_eq!(read_small(lzw(ROOM / 2)), words(&[]));
    assert_eq!(read_small(lzw(16 * ROOM)), wrong(BYTES));
    // One after the other undoes a prediction, whose rows start with how they are predicted.
    let rows: String = [&small, &blank(8)[..]]
        .concat()
        .as_bytes()
        .chunks(8)
        .map(|row| format!("\0{}", as_text(row)))
        .collect();
    let predicted = "/Filter[/FlateDecode/AHx]/DecodeParms[<</Predictor 12/Columns 16>>null]";
    let hex: String = small.bytes().map(|byte| format!("{byte:02x}")).collect();
    let hex_rows = hex.as_bytes().chunks(16);
    let hex_rows: String = hex_rows.map(|row| format!("\0{}", as_text(row))).collect();
    let page = content(stream(predicted, &deflated(&hex_rows, true)));
    assert_eq!(read_small(page), words(&["hello"]));
    let predicted = "/Filter/FlateDecode/DecodeParms<</Predictor 15/Columns 8>>";
    let page = content(stream(predicted, &deflated(&rows, true)));
    assert_eq!(read_small(page), words(&["hello"]));
}

#[test]
fn the_tables_of_a_file_are_within_the_limit() {
    let member = |body: String, more: &str| flate(&format!("/Type/ObjStm/N 1{more}"), &body);
    let in_stream = |object: String, more: &str| {
        let more = more.to_owned();
        let packed = Place::Own(member(object, &more));
        hello_and(vec![(10, packed), (20, Place::Within(10, 0))])
    };
    let small = in_stream("20 0 null".into(), "/First 5");
    assert_eq!(read_small(with_table(small, "", 0)), words(&["hello"]));
    let large = format!("20 0 null{}", blank(16 * ROOM));
    let bomb = with_table(in_stream(large.clone(), "/First 5"), "", 0);
    assert_eq!(read_small(bomb.clone()), wrong(TABLES));
    // Also when the table is lost, and all streams are gone through to find objects.
    let at = last_start(&bomb);
    let lost = [&bomb[..at], b"trailer<</Root 1 0 R>>"].concat();
    assert_eq!(read_small(lost), wrong(TABLES));
    // The table itself: each of its rows takes more memory than it has bytes.
    assert_eq!(read_small(with_table(hello(), "", 500)), words(&["hello"]));
    assert_eq!(read_small(with_table(hello(), "", 5000)), wrong(TABLES));
    // Something that only looks like the end of the stream hides nothing.
    let blanks = as_bytes(&deflated(&large, true));
    let head = as_bytes("endstream");
    let mut stored = vec![0, head.len() as u8, 0, !(head.len() as u8), 0xff];
    stored.extend(&head);
    stored.extend(&blanks[2..]);
    let hidden = format!(
        "<</Type/ObjStm/N 1/First 14/Length 30 0 R/Filter/FlateDecode>>stream\n{}\nendstream",
        as_text(&stored)
    );
    let objects = hello_and(vec![
        (10, Place::Own(hidden)),
        (30, Place::Own(stored.len().to_string())),
        (20, Place::Within(10, 0)),
    ]);
    assert_eq!(read_small(with_table(objects, "", 0)), wrong(TABLES));
}

#[test]
fn a_table_counts_each_time_it_is_read() {
    // Each end names the same table again, with one more of the spaces before it.
    let named = |times: usize| {
        let whole = page(&at(72, 72, "hello"));
        let mut out = whole[..last_start(&whole)].to_vec();
        let first = as_text(&whole).rfind("xref\n0").unwrap();
        let blanks = out.len();
        out.extend(as_bytes(&blank(times + 1)));
        let rows = as_text(&vec![0; 9 * 200]);
        let table = flate("/Type/XRef/W[1 4 4]/Size 9/Root 1 0 R/Index[0 200]", &rows);
        out.extend(as_bytes(&format!("99 0 obj\n{table}\nendobj\n")));
        let mut previous = first;
        for time in 0..times {
            let end = out.len();
            let place = blanks + time;
            out.extend(as_bytes(&format!(
                "xref\n0 0\ntrailer\n<</Size 9/Root 1 0 R/XRefStm {place}/Prev {previous}>>\n"
            )));
            previous = end;
        }
        out.extend(as_bytes(&format!("startxref\n{previous}\n%%EOF")));
        out
    };
    assert!(read_small(named(2)).is_ok());
    assert_eq!(read_small(named(100)), wrong(TABLES));
}

#[test]
fn what_is_not_closed_takes_no_time() {
    let hello = |more: String| {
        let end = format!("9 0 obj null endobj\n{more}\n");
        let bytes = page(&at(72, 72, "hello"));
        let at = as_text(&bytes).rfind("xref\n0").unwrap();
        let (objects, table) = bytes.split_at(at);
        let table = replaced(
            table.to_vec(),
            &at.to_string(),
            &(at + end.len()).to_string(),
        );
        [objects, &as_bytes(&end), &table].concat()
    };
    for comment in [" obj%", " obj% trailer%", " 1% 2 0% "] {
        let comment = format!("%{}", comment.repeat(100_000));
        assert_eq!(read(hello(comment)), words(&["hello"]));
    }
    for open in [
        "1 0 obj(",
        "1 0 obj<</A(",
        " <</A[(",
        "trailer<</A[<</B(",
        " obj<</A%\n",
    ] {
        let started = Instant::now();
        let said = read(hello(open.repeat(2_000)));
        assert!(
            said == wrong(DAMAGED) || said == words(&["hello"]),
            "{said:?}"
        );
        assert!(started.elapsed() < Duration::from_secs(15), "{open}");
    }
}

#[test]
fn the_length_of_an_object_stream_is_an_object_of_its_own() {
    let number_in = |length: usize, body: &str| {
        let dict = format!("/Type/ObjStm/N 1/First 5/Length {length} 0 R");
        Place::Own(format!("<<{dict}>>stream\n{body}\nendstream"))
    };
    // As programs that write a file without going back do it.
    let body = "20 0 null";
    let own = vec![
        (10, number_in(11, body)),
        (11, Place::Own(body.len().to_string())),
        (20, Place::Within(10, 0)),
    ];
    let file = with_table(hello_and(own), "", 0);
    assert_eq!(read(file), words(&["hello"]));
    // Each length is in the next stream, so that all are open at the same time.
    let mut chain = Vec::new();
    for link in 0..2000 {
        let (stream, member) = (10_000 + link, 50_000 + link);
        let body = format!("{member} 77");
        let first = format!("{member} 0 ").len();
        let dict = format!("/Type/ObjStm/N 1/First {first}/Length {} 0 R", member + 1);
        let body = format!("{member} 0 {}", &body[body.len() - 2..]);
        let object = format!("<<{dict}>>stream\n{body}\nendstream");
        chain.push((stream, Place::Own(object)));
        chain.push((member, Place::Within(stream, 0)));
    }
    let said = read(with_table(hello_and(chain), "", 0)).unwrap_err();
    assert_eq!(said, DAMAGED);
}

#[test]
fn a_font_is_within_the_limit_also_when_it_says_it_is_an_image() {
    let font = |entry: &str| {
        format!("/Font<</F1<</Type/Font/Subtype/TrueType/BaseFont/A/FontDescriptor<<{entry}>>>>>>")
    };
    let hello = stream("", &at(72, 72, "hello"));
    let packed = |dict: &str| flate(dict, &blank(16 * ROOM));
    for dict in ["", "/Subtype/Image/Width 1/Height 1"] {
        let page = drawing(hello.clone(), &font("/FontFile2 5 0 R"), &[packed(dict)]);
        assert_eq!(read_small(page), wrong(BYTES), "{dict}");
    }
    let font = "/Font<</F1<</Type/Font/Subtype/Type1/BaseFont/Helvetica/ToUnicode 5 0 R>>>>";
    let page = drawing(hello.clone(), font, &[packed("")]);
    assert_eq!(read_small(page), wrong(BYTES));
    // An image is never unpacked, whether it is drawn or not.
    let image = packed("/Subtype/Image/Width 9/Height 9/BitsPerComponent 8/ColorSpace/DeviceGray");
    assert_eq!(read_small(drawn(&[image])), words(&["after"]));
}

#[test]
fn a_form_counts_each_time_it_is_drawn() {
    let half = flate("/Subtype/Form/BBox[0 0 9 9]", &blank(ROOM / 2 - 2000));
    let page = |times: usize| {
        let resources = format!("/XObject<</X 5 0 R>>{}", helvetica());
        let content = stream("", &"/X Do ".repeat(times));
        drawing(content, &resources, std::slice::from_ref(&half))
    };
    assert_eq!(read_small(page(2)), words(&[]));
    assert_eq!(read_small(page(3)), wrong(BYTES));
    // Each draws the next one twice, which takes long, although all of it is short.
    let next = |form| format!("/Resources<</XObject<</X {} 0 R>>>>", 6 + form);
    let mut doubling: Vec<_> = (0..20).map(|at| form(&next(at), "/X Do /X Do")).collect();
    doubling.push(form("", ""));
    assert_eq!(read(drawn(&doubling)), wrong(BYTES));
}

#[test]
fn a_form_that_draws_itself_or_is_very_deep_is_refused() {
    let itself = form("/Resources<</XObject<</X 5 0 R>>>>", "/X Do");
    assert_eq!(read(drawn(&[itself])), wrong(FORM));
    let next = |form| format!("/Resources<</XObject<</X {} 0 R>>>>", 6 + form);
    let chain = |forms: usize| {
        let mut chain: Vec<_> = (1..forms).map(|at| form(&next(at - 1), "/X Do")).collect();
        chain.push(form("", ""));
        drawn(&chain)
    };
    assert_eq!(read(chain(32)), words(&["after"]));
    assert_eq!(read(chain(33)), wrong(FORM));
}

#[test]
fn damage_in_a_form_is_said() {
    let hidden = at(72, 200, SECRET);
    let packed = deflated(&hidden, true);
    let cut = &packed.chars().collect::<Vec<_>>()[..packed.chars().count() / 2];
    let fonts = format!("/Resources<<{}>>/Filter/FlateDecode", helvetica());
    let whole = form(&fonts, &packed);
    assert_eq!(read(drawn(&[whole])), words(&["after", SECRET]));
    let damaged = [
        form(&fonts, &format!("{SECRET} is not packed")),
        form(&fonts, &cut.iter().collect::<String>()),
        stream("/Subtype/Form", &hidden),
        stream("/Subtype/Form/BBox[0 0 9]", &hidden),
        stream("/BBox[0 0 612 792]", &hidden),
        "null".to_owned(),
    ];
    for form in damaged {
        assert_eq!(
            read(drawn(std::slice::from_ref(&form))),
            wrong(FORM),
            "{form}"
        );
        // One that is there but is not drawn does no harm.
        let page = pages(HELVETICA, &[("", &at(72, 72, "after"))], &[form]);
        assert_eq!(read(page), words(&["after"]));
    }
    let stamp = |flags: u8| {
        let note =
            format!("/Annots[<</Subtype/Stamp/F {flags}/Rect[0 0 612 792]/AP<</N 3 0 R>>>>]");
        let cut = form(&fonts, &cut.iter().collect::<String>());
        pages(HELVETICA, &[(&note, &at(72, 72, "after"))], &[cut])
    };
    assert_eq!(read(stamp(4)), wrong(FORM));
    assert_eq!(read(stamp(2)), words(&["after"]));
}

#[test]
fn a_function_counts_each_time_it_is_part_of_another() {
    let next = |at: usize| {
        let both = format!("{0} 0 R {0} 0 R", 6 + at);
        format!("<</FunctionType 3/Domain[0 1]/Functions[{both}]/Bounds[.5]/Encode[0 1 0 1]>>")
    };
    let last = "<</FunctionType 2/Domain[0 1]/C0[0]/C1[1]/N 1>>".to_owned();
    let page = |count: usize| {
        let mut functions: Vec<_> = (0..count).map(next).collect();
        functions.push(last.clone());
        let resources = format!(
            "/ColorSpace<</C[/Separation/A/DeviceGray 5 0 R]>>{}",
            helvetica()
        );
        let content = format!("/C cs {}", at(72, 72, "hello"));
        drawing(stream("", &content), &resources, &functions)
    };
    assert_eq!(read(page(5)), words(&["hello"]));
    assert_eq!(read(page(30)), wrong(BYTES));
}

/// A page that says hello after `content`, with these entries in its resources.
fn hello_after(content: &str, resources: &str, more: &[String]) -> Vec<u8> {
    let content = format!("{content} {}", at(72, 72, "hello"));
    let resources = format!("{resources}{}", helvetica());
    drawing(stream("", &content), &resources, more)
}

/// A function that has its values in a stream of so many bytes.
fn sampled(bits: usize, bytes: usize) -> String {
    let size = bytes * 8 / bits;
    let entries =
        format!("/FunctionType 0/Domain[0 1]/Range[0 1]/BitsPerSample {bits}/Size[{size}]");
    flate(&entries, &"\0".repeat(bytes))
}

#[test]
fn data_that_takes_more_once_it_is_read_counts_as_that() {
    let color = "/ColorSpace<</C[/Separation/A/DeviceGray 5 0 R]>>";
    let page = |function| hello_after("/C cs", color, &[function]);
    // Each value takes four bytes, also one of a single bit.
    assert_eq!(read_small(page(sampled(8, ROOM / 8))), words(&["hello"]));
    assert_eq!(read_small(page(sampled(1, ROOM / 8))), wrong(BYTES));
    // As do the points of a mesh.
    let mesh = |bytes: usize| {
        let entries = "/ShadingType 4/ColorSpace/DeviceGray/BitsPerCoordinate 1/BitsPerComponent 1\
                       /BitsPerFlag 2/Decode[0 1 0 1 0 1]";
        let mesh = flate(entries, &"\0".repeat(bytes));
        hello_after("/S sh", "/Shading<</S 5 0 R>>", &[mesh])
    };
    assert_eq!(read_small(mesh(16)), words(&["hello"]));
    assert_eq!(read_small(mesh(ROOM / 64)), wrong(BYTES));
}

#[test]
fn what_several_have_in_common_counts_as_often_as_it_is_unpacked() {
    let each = |count: usize, one: &dyn Fn(usize) -> String| -> String {
        (0..count).map(|at| format!("/C{at}{}", one(at))).collect()
    };
    let blanks = || flate("", &blank(ROOM / 8));
    let palettes = |count| {
        let all = each(count, &|at| format!("[/Indexed/DeviceGray {at} 5 0 R]"));
        hello_after("", &format!("/ColorSpace<<{all}>>"), &[blanks()])
    };
    assert_eq!(read_small(palettes(2)), words(&["hello"]));
    assert_eq!(read_small(palettes(20)), wrong(BYTES));
    let texts = |count| {
        let all = each(count, &|at| {
            format!("<</Type/Font/Subtype/Type1/BaseFont/Courier/Q {at}/ToUnicode 5 0 R>>")
        });
        let resources = format!("/Font<<{HELVETICA}{all}>>");
        let hello = stream("", &at(72, 72, "hello"));
        drawing(hello, &resources, &[flate("", &"<41>".repeat(ROOM / 1024))])
    };
    assert_eq!(read_small(texts(2)), words(&["hello"]));
    assert_eq!(read_small(texts(20)), wrong(BYTES));
    // The library reads the program of a font only once, whatever number of fonts has it.
    let programs = |count| {
        let all = each(count, &|at| {
            format!("<</Type/Font/Subtype/TrueType/Q {at}/FontDescriptor<</FontFile2 5 0 R>>>>")
        });
        let resources = format!("/Font<<{HELVETICA}{all}>>");
        drawing(stream("", &at(72, 72, "hello")), &resources, &[blanks()])
    };
    assert_eq!(read_small(programs(20)), words(&["hello"]));
    // A function is read again for each part of another, and each time that a state is set.
    let joined = |count: usize| {
        let parts = "5 0 R ".repeat(count);
        let bounds: String = (1..count).map(|at| format!("0.{at:02} ")).collect();
        let encode = "0 1 ".repeat(count);
        let joined = format!(
            "<</FunctionType 3/Domain[0 1]/Functions[{parts}]/Bounds[{bounds}]/Encode[{encode}]>>"
        );
        let color = "/ColorSpace<</C[/Separation/A/DeviceGray 6 0 R]>>";
        hello_after("/C cs", color, &[sampled(8, ROOM / 64), joined])
    };
    assert_eq!(read_small(joined(2)), words(&["hello"]));
    assert_eq!(read_small(joined(30)), wrong(BYTES));
    let states = |count: usize| {
        let state = "/ExtGState<</G<</TR 5 0 R>>>>";
        hello_after(&"q /G gs ".repeat(count), state, &[sampled(8, ROOM / 64)])
    };
    assert_eq!(read_small(states(2)), words(&["hello"]));
    assert_eq!(read_small(states(30)), wrong(BYTES));
}

#[test]
fn code_in_an_attached_file_is_not_taken_for_damaged_objects() {
    let attached = |code: String| {
        let attached = stream("/Type/EmbeddedFile", &code);
        read(hello_after("", "", &[attached]))
    };
    let lines = "  std::cout << \"value \" << x << std::endl;\n".repeat(1000);
    assert_eq!(
        attached(format!("int main() {{\n{lines}}}\n")),
        words(&["hello"])
    );
    let flags = (0..1500).map(|at| format!("#define FLAG_{at} (1 << {})\n", at % 32));
    assert_eq!(attached(flags.collect()), words(&["hello"]));
}

#[test]
fn ordinary_data_that_is_used_often_is_read() {
    // The library reads a gradient once, whatever number of shapes is filled with it.
    let gradient = "/Shading<</S <</ShadingType 2/ColorSpace/DeviceGray/Coords[0 0 9 0]\
                    /Function 5 0 R>>>>";
    let filled = "q 0 0 9 9 re W n /S sh Q ".repeat(200);
    let page = hello_after(&filled, gradient, &[sampled(8, ROOM / 64)]);
    assert_eq!(read_small(page), words(&["hello"]));
    // These name no function that would have to be read.
    let state = "/ExtGState<</G<</TR/Identity/TR2/Default>>>>";
    let page = hello_after(&"/G gs ".repeat(200), state, &[]);
    assert_eq!(read_small(page), words(&["hello"]));
    // Points of a usual size.
    let entries = "/ShadingType 4/ColorSpace/DeviceRGB/BitsPerCoordinate 32/BitsPerComponent 8\
                   /BitsPerFlag 8/Decode[0 1 0 1 0 1 0 1 0 1]";
    let mesh = flate(entries, &"\0".repeat(12 * 399));
    let page = hello_after("/S sh", "/Shading<</S 5 0 R>>", &[mesh]);
    assert_eq!(read_small(page), words(&["hello"]));
    let codes: String = (0..800)
        .map(|at| format!("<{at:04X}> <{at:04X}>\n"))
        .collect();
    let codes = format!("800 beginbfchar\n{codes}endbfchar");
    let font = "/A<</Type/Font/Subtype/Type1/BaseFont/Courier/ToUnicode 5 0 R>>";
    let resources = format!("/Font<<{HELVETICA}{font}>>");
    let hello = stream("", &at(72, 72, "hello"));
    let page = drawing(hello, &resources, &[flate("", &codes)]);
    assert_eq!(read_small(page), words(&["hello"]));
}

#[test]
fn a_list_of_widths_counts_for_each_font_that_has_it() {
    let page = |count: usize, widths: String| {
        let fonts: String = (0..count)
            .map(|at| {
                format!(
                    "/F{at}<</Type/Font/Subtype/Type0/BaseFont/A{at}/Encoding/Identity-H\
                     /DescendantFonts[<</Type/Font/Subtype/CIDFontType2/BaseFont/A{at}\
                     /CIDSystemInfo<</Registry(Adobe)/Ordering(Identity)/Supplement 0>>\
                     /W 5 0 R>>]>>"
                )
            })
            .collect();
        let resources = format!("/Font<<{HELVETICA}{fonts}>>");
        let ones = format!("[{}]", "1 ".repeat(400));
        drawing(
            stream("", &at(72, 72, "hello")),
            &resources,
            &[widths, ones],
        )
    };
    let own = || format!("[0[{}]]", "1 ".repeat(400));
    assert_eq!(read_small(page(2, own())), words(&["hello"]));
    assert_eq!(read_small(page(20, own())), wrong(BYTES));
    // One list can name another several times.
    let named = |count: usize| {
        let parts = (0..count).map(|at| format!("{} 6 0 R ", at * 400));
        format!("[{}]", parts.collect::<String>())
    };
    assert_eq!(read_small(page(1, named(2))), words(&["hello"]));
    assert_eq!(read_small(page(1, named(40))), wrong(BYTES));
}

#[test]
fn what_is_gone_over_again_counts_again() {
    // Those of an image are read each time that it is drawn.
    let drawn = |count: usize| {
        let image = "/Type/XObject/Subtype/Image/Width 1/Height 1/BitsPerComponent 8\
                     /ColorSpace[/Indexed/DeviceGray 1 6 0 R]";
        let more = [stream(image, "a"), flate("", &blank(ROOM / 16))];
        hello_after(&"/X Do ".repeat(count), "/XObject<</X 5 0 R>>", &more)
    };
    assert_eq!(read_small(drawn(2)), words(&["hello"]));
    assert_eq!(read_small(drawn(40)), wrong(BYTES));
    // And all others are at least gone through, to see whether they are known.
    let set = |count: usize| {
        let names = "/A ".repeat(2000);
        let color = format!("[/DeviceN[{names}]/DeviceGray 1]");
        hello_after(&"/C cs ".repeat(count), "/ColorSpace<</C 5 0 R>>", &[color])
    };
    assert_eq!(read_small(set(5)), words(&["hello"]));
    assert_eq!(read_small(set(100)), wrong(BYTES));
    // So are the resources of a form, and what those have.
    let formed = |count: usize| {
        let form = form("/Resources<</XObject 6 0 R>>", "");
        let named = format!("<<{}>>", "/A 1 ".repeat(1000));
        let resources = "/XObject<</X 5 0 R>>";
        hello_after(&"/X Do ".repeat(count), resources, &[form, named])
    };
    assert_eq!(read_small(formed(5)), words(&["hello"]));
    assert_eq!(read_small(formed(60)), wrong(BYTES));
}

#[test]
fn the_ends_of_images_in_the_content_are_found_soon_or_not_at_all() {
    let image = "q 9 0 0 9 0 0 cm BI /W 1 /H 1 /BPC 8 /CS /G ID a EI Q ";
    let page = |content: String| hello_after(&content, "", &[]);
    assert_eq!(read_small(page(image.repeat(300))), words(&["hello"]));
    let after = image.to_owned() + &at(72, 700, "THEIR WEI BI HEIR");
    let read_after = read_small(page(after.repeat(20)));
    assert!(read_after.is_ok_and(|words| words.contains(&"hello".to_owned())));
    // Each end can be one of several, and what follows says which. That has images again.
    let several = "BI /W 1 /H 1 /BPC 8 /CS /G ID a EI EI ".repeat(40);
    let one = image.replace(" Q", "") + &" EI ".repeat(2_000) + "\u{ff} EI ";
    let unclosed = image.replace(" Q", " EI") + &"BI /A (".repeat(2_000);
    for content in [several, one, unclosed] {
        let started = Instant::now();
        assert_eq!(read_small(page(content)), wrong(BYTES));
        assert!(started.elapsed() < Duration::from_secs(15));
    }
}

#[test]
fn a_form_that_was_drawn_before_can_be_too_deep_later() {
    let next = |form: usize| format!("/Resources<</XObject<</X {form} 0 R>>>>");
    // Two chains of 20 forms: the first is by itself, and the other has it at its end.
    let mut forms: Vec<_> = (0..19).map(|at| form(&next(6 + at), "/X Do")).collect();
    forms.push(form("", ""));
    forms.extend((0..19).map(|at| form(&next(26 + at), "/X Do")));
    forms.push(form(&next(5), "/X Do"));
    let both = "/XObject<</A 5 0 R/B 25 0 R>>";
    assert_eq!(read(hello_after("/A Do", both, &forms)), words(&["hello"]));
    assert_eq!(read(hello_after("/A Do /B Do", both, &forms)), wrong(FORM));
    assert_eq!(read(hello_after("/B Do /A Do", both, &forms)), wrong(FORM));
}

#[test]
fn many_large_pages_can_be_read_one_after_the_other() {
    // Each takes more than half of the room, and nothing is wrong with any.
    let hello = format!("/C cs {}", at(72, 72, "hello"));
    let color = |page| format!("/C{page}[/Separation/A/DeviceGray {page} 0 R]");
    let kids: String = (0..8)
        .map(|page| format!("{} 0 R ", 4 + 2 * page))
        .collect();
    let mut objects = vec![
        "<</Type/Catalog/Pages 2 0 R>>".to_owned(),
        format!("<</Type/Pages/Kids[{kids}]/Count 8/MediaBox[0 0 612 792]>>"),
        stream("", &hello),
    ];
    for page in 0..8 {
        let colors = color(5 + 2 * page);
        let resources = format!("/ColorSpace<<{colors}>>{}", helvetica());
        objects.push(format!(
            "<</Type/Page/Parent 2 0 R/Contents 3 0 R/Resources<<{resources}>>>>"
        ));
        objects.push(sampled(8, ROOM / 8));
    }
    assert_eq!(read_small(file(&objects)), words(&["hello"; 8]));
}

#[test]
fn what_a_page_holds_on_to_counts() {
    let hello = at(72, 72, "hello");
    // Points of a path that is never drawn, or of many that are.
    let points = "1 1 l ".repeat(40_000);
    let path = format!("0 0 m {points}");
    let page = |content: String| content_of(&content);
    assert_eq!(read_small(page(path)), wrong(BYTES));
    let drawn = format!("0 0 m {} S ", "1 1 l ".repeat(1000)).repeat(10);
    assert_eq!(read_small(page(drawn + &hello)), words(&["hello"]));
    // States that are kept, and not taken back.
    assert_eq!(read_small(page("q ".repeat(5000))), wrong(BYTES));
    let taken_back = "q Q ".repeat(5000) + &hello;
    assert_eq!(read_small(page(taken_back)), words(&["hello"]));
}

fn content_of(text: &str) -> Vec<u8> {
    content(flate("", text))
}

#[test]
fn shown_text_is_within_the_limit() {
    let most = |tokens| move |limits: &mut Limits| limits.pdf_tokens = Some(tokens);
    let long = at(9, 9, &"a".repeat(300_000));
    assert_eq!(read(content_of(&long)), wrong(TOKENS));
    let five = || content_of(&at(72, 72, "hello"));
    assert_eq!(read_with(five(), most(5)), words(&["hello"]));
    assert_eq!(read_with(five(), most(4)), wrong(TOKENS));
    // Every operator that shows text, and only the texts of an array.
    let all = "BT /F1 9 Tf 9 700 Td 12 TL (a) Tj [(b) -2000 (c)] TJ (d) ' 0 0 (e) \" ET";
    let shown = words(&["a", "b", "c", "d", "e"]);
    let read_all = |tokens| read_with(content_of(all), most(tokens));
    assert_eq!(
        read_all(5).map(|words| words.concat()),
        shown.map(|w| w.concat())
    );
    assert_eq!(read_all(4), wrong(TOKENS));
    // A form counts each time.
    let fonts = format!("/Resources<<{}>>", helvetica());
    let hello = form(&fonts, &at(72, 200, "hello"));
    let page = || {
        let resources = "/XObject<</X 5 0 R>>";
        drawing(
            stream("", "/X Do /X Do"),
            resources,
            std::slice::from_ref(&hello),
        )
    };
    assert_eq!(read_with(page(), most(10)), words(&["hello"]));
    assert_eq!(read_with(page(), most(9)), wrong(TOKENS));
    // Text that cuts out a shape is kept as outlines, until the end of the text.
    let clipping = |mode: u8| format!("BT /F1 9 Tf 9 9 Td {mode} Tr (hello) Tj ET");
    for (mode, least) in [(2, 5), (3, 5), (4, 80), (7, 80)] {
        let page = || content_of(&clipping(mode));
        assert!(read_with(page(), most(least)).is_ok(), "{mode}");
        assert_eq!(read_with(page(), most(least - 1)), wrong(TOKENS), "{mode}");
    }
}

#[test]
fn thousands_of_fonts_take_no_time() {
    let fonts: String = (0..5000)
        .map(|font| {
            let width = 1000 + font;
            format!(
                "/G{font}<</Type/Font/Subtype/Type1/BaseFont/Helvetica/FirstChar 97\
                 /LastChar 97/Widths[{width}]>>"
            )
        })
        .collect();
    let shown = "(a) Tj ".repeat(50_000);
    let text = format!("BT /G4999 1 Tf 1 0 0 1 9 9 Tm {shown} ET");
    let page = drawing(flate("", &text), &format!("/Font<<{fonts}>>"), &[]);
    assert!(read(page).is_ok());
}

#[test]
fn an_encrypted_file_is_refused() {
    let hello = || page(&at(72, 72, "hello"));
    let encrypted = |entry: &str| {
        let trailer = format!("/Root 1 0 R/Encrypt {entry}/ID[(a)(a)]");
        replaced(hello(), "/Root 1 0 R", &trailer)
    };
    let text = "a".repeat(32);
    let password = format!("<</Filter/Standard/V 1/R 2/O({text})/U({text})/P -4>>");
    let ways = [
        &password[..],
        "<</Filter/Adobe.PubSec/V 4>>",
        "77 0 R",
        "<<>>",
    ];
    for entry in ways {
        assert_eq!(read(encrypted(entry)), wrong(ENCRYPTED), "{entry}");
    }
    let table = with_table(hello_and(Vec::new()), "/Encrypt<</Filter/Standard>>", 0);
    assert_eq!(read(table), wrong(ENCRYPTED));
    let error = Case::new(&encrypted("77 0 R")).error();
    assert!(error.remediation.unwrap().contains("without a password"));
    // None of these is encrypted.
    let inside = "%PDF-1.4\n7 0 obj<</Type/Catalog>>endobj\n\
                  trailer <</Size 9/Root 7 0 R/Encrypt 8 0 R>>\nstartxref\n9\n%%EOF";
    let attached = drawing(
        stream("", &at(72, 72, "hello")),
        &helvetica(),
        &[stream("/Type/EmbeddedFile", inside)],
    );
    assert_eq!(read(attached.clone()), words(&["hello"]));
    // Also when the table of the file is lost.
    let end = last_start(&attached);
    let lost = [&attached[..end], b"startxref\n99999\n%%EOF"].concat();
    assert_eq!(read(lost), words(&["hello"]));
    assert_eq!(read(encrypted("null")), words(&["hello"]));
    let shown = at(72, 72, "trailer <</Encrypt 1 0 R>>");
    assert_eq!(
        read(page(&shown)),
        words(&["trailer", "<</Encrypt", "1", "0", "R>>"])
    );
}

#[test]
fn a_damaged_table_is_made_again_or_refused() {
    let hello = page(&at(72, 72, "hello"));
    let at = last_start(&hello);
    let elsewhere = [&hello[..at], b"startxref\n99999\n%%EOF"].concat();
    assert_eq!(read(elsewhere), words(&["hello"]));
    let itself = replaced(
        hello.clone(),
        "/Root 1 0 R",
        &format!("/Root 1 0 R/Prev {at}"),
    );
    assert_eq!(read(itself), words(&["hello"]));
    for length in (0..hello.len()).step_by(97) {
        // Without its end the file is still whole, when all its objects are.
        let said = read(hello[..length].to_vec());
        let is_known = |said: &String| said.starts_with("INVALID_PDF");
        assert!(said == words(&["hello"]) || said.is_err_and(|said| is_known(&said)));
    }
    // Lists that are in each other, and arrays that are.
    let deep = "[".repeat(100_000) + &"]".repeat(100_000);
    let nested = with_table(hello_and(vec![(5, Place::Own(deep))]), "", 0);
    assert_eq!(read(nested), words(&["hello"]));
    let mut lists = vec!["<</Type/Catalog/Pages 2 0 R>>".to_owned()];
    let next = |list| format!("<</Type/Pages/MediaBox[0 0 9 9]/Kids[{} 0 R]>>", 3 + list);
    lists.extend((0..5000).map(next));
    lists.push("<</Type/Page>>".into());
    assert_eq!(read(file(&lists)), words(&[]));
}

#[test]
fn damaged_content_shows_nothing_of_itself() {
    let damaged = [
        stream("/Filter/FlateDecode", SECRET),
        stream("/Filter/LZWDecode", &format!("\u{ff}{SECRET}")),
        stream("/Filter/ASCII85Decode", &format!("{SECRET}|")),
        stream("/Filter/ASCIIHexDecode", SECRET),
        stream("/Filter/RunLengthDecode", "\u{5}abcdef"),
        stream("/Filter/DCTDecode", SECRET),
        stream(&format!("/Filter[{}]", "/AHx".repeat(17)), ""),
        stream("/F(elsewhere)", &at(72, 72, SECRET)),
    ];
    for stream in damaged {
        assert_eq!(read(content(stream.clone())), wrong(CONTENT), "{stream}");
    }
}

/// Is cancelled a while after a run starts to read its sources.
struct Later(Arc<AtomicBool>, Duration);

impl Cancellation for Later {
    fn flag(&self) -> &AtomicBool {
        &self.0
    }

    fn entered(&self, phase: RunPhase) {
        if phase == RunPhase::Parse {
            let (flag, wait) = (Arc::clone(&self.0), self.1);
            let cancel = move || {
                std::thread::sleep(wait);
                flag.store(true, Ordering::Release);
            };
            match wait.is_zero() {
                true => cancel(),
                false => drop(std::thread::spawn(cancel)),
            }
        }
    }
}

#[test]
fn a_cancelled_run_ends_soon_and_leaves_nothing() {
    let full: String = (0..60)
        .map(|line| at(9, 12 * line + 12, &"word ".repeat(20)))
        .collect();
    let case = Case::new(&pages(HELVETICA, &[("", full.as_str()); 1000], &[]));
    let bundle = case.dir.path().canonicalize().unwrap().join("bundle");
    // Before the file is opened, and while its pages are read.
    for wait in [0, 400] {
        let cancel = Later(Arc::default(), Duration::from_millis(wait));
        let start = Instant::now();
        let (recipe, bindings, policy) = (&case.recipe, &case.bindings, &case.policy);
        let context = iresiphi::ExecutionContext::default();
        let report = context.run_bundle(recipe, bindings, policy, &bundle, &cancel);
        assert_eq!(report.status.to_string(), "cancelled");
        assert_eq!(report.diagnostics[0].code, "CANCELLED");
        assert_eq!(report.diagnostics[0].phase.as_str(), "source");
        assert!(start.elapsed() < Duration::from_millis(wait + 2000));
        assert!(!bundle.exists());
    }
}
