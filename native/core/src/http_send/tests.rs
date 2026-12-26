use super::*;

fn no_headers(_: &str) -> Option<String> {
    None
}

fn header_of(pairs: &[(&str, &str)]) -> impl Fn(&str) -> Option<String> {
    let pairs: Vec<(String, String)> = pairs
        .iter()
        .map(|(name, value)| ((*name).to_string(), (*value).to_string()))
        .collect();
    move |name| {
        pairs
            .iter()
            .find(|(candidate, _)| candidate == name)
            .map(|(_, value)| value.clone())
    }
}

fn expect_error(status: u16, headers: Vec<Header>) -> SendPlan {
    SendPlan::Error { status, headers }
}

// ---- FileStat ----

#[test]
fn mtime_rounds_half_up() {
    // 1699999999999.999 rounds up to 1700000000000 (Node's dateFromMs).
    let stat = FileStat {
        size: 1,
        mtime_ms: 1699999999999.999,
    };
    assert_eq!(node_mtime(&stat), 1_700_000_000_000.0);

    let stat = FileStat {
        size: 1,
        mtime_ms: 1699999999123.4,
    };
    assert_eq!(node_mtime(&stat), 1_699_999_999_123.0);

    let stat = FileStat {
        size: 1,
        mtime_ms: 1234567890000.0005,
    };
    assert_eq!(node_mtime(&stat), 1_234_567_890_000.0);

    let stat = FileStat {
        size: 1,
        mtime_ms: -2.5,
    };
    assert_eq!(
        node_mtime(&stat),
        -2.0,
        "JS Math.round ties toward +Infinity"
    );

    let stat = FileStat {
        size: 1,
        mtime_ms: f64::NAN,
    };
    assert!(node_mtime(&stat).is_nan());

    let stat = FileStat {
        size: 1,
        mtime_ms: 8.64e15 + 1.0,
    };
    assert!(node_mtime(&stat).is_nan());
}

#[test]
fn etag_matches_node() {
    let stat = FileStat {
        size: 1000,
        mtime_ms: 1699999999123.4,
    };
    assert_eq!(etag(&stat), "W/\"3e8-18bcfe56493\"");
    let stat = FileStat {
        size: 0,
        mtime_ms: 1600000000500.0,
    };
    assert_eq!(etag(&stat), "W/\"0-174876e81f4\"");
    // Rounding happens before the hex conversion.
    let stat = FileStat {
        size: 1000,
        mtime_ms: 1699999999999.999,
    };
    assert_eq!(etag(&stat), "W/\"3e8-18bcfe56800\"");
}

// ---- Dates ----

#[test]
fn utc_string_matches_node() {
    assert_eq!(utc_string(0.0), "Thu, 01 Jan 1970 00:00:00 GMT");
    assert_eq!(utc_string(-1.0), "Wed, 31 Dec 1969 23:59:59 GMT");
    assert_eq!(utc_string(784111777000.0), "Sun, 06 Nov 1994 08:49:37 GMT");
    assert_eq!(
        utc_string(253402300800000.0),
        "Sat, 01 Jan 10000 00:00:00 GMT"
    );
    assert_eq!(
        utc_string(-62167219200000.0),
        "Sat, 01 Jan 0000 00:00:00 GMT"
    );
    assert_eq!(
        utc_string(-62167219200001.0),
        "Fri, 31 Dec -0001 23:59:59 GMT"
    );
    assert_eq!(
        utc_string(8640000000000000.0),
        "Sat, 13 Sep 275760 00:00:00 GMT"
    );
    assert_eq!(
        utc_string(-8640000000000000.0),
        "Tue, 20 Apr -271821 00:00:00 GMT"
    );
    assert_eq!(utc_string(8640000000000001.0), "Invalid Date");
    assert_eq!(utc_string(f64::NAN), "Invalid Date");
    // new Date(x) truncates toward zero.
    assert_eq!(utc_string(784111777999.9), "Sun, 06 Nov 1994 08:49:37 GMT");
}

#[test]
fn parse_http_date_http_formats() {
    assert_eq!(
        parse_http_date("Sun, 06 Nov 1994 08:49:37 GMT"),
        Some(784111777000.0)
    );
    assert_eq!(
        parse_http_date("Sunday, 06-Nov-94 08:49:37 GMT"),
        Some(784111777000.0)
    );
    assert_eq!(
        parse_http_date("Sun Nov  6 08:49:37 1994"),
        Some(784111777000.0)
    );
    assert_eq!(
        parse_http_date("Sun, 06 Nov 1994 08:49 GMT"),
        Some(784111740000.0)
    );
    assert_eq!(
        parse_http_date("Sun, 06 Nov 94 08:49:37 GMT"),
        Some(784111777000.0)
    );
    assert_eq!(
        parse_http_date("Sun, 06 Nov 1094 08:49:37 GMT"),
        Some(-27617123423000.0)
    );
    assert_eq!(parse_http_date("garbage"), None);
    assert_eq!(parse_http_date(""), None);
    assert_eq!(parse_http_date("Sun, 06 Nov 1994 08:49:37 GMT extra"), None);
}

#[test]
fn parse_http_date_iso() {
    assert_eq!(
        parse_http_date("1994-11-06T08:49:37Z"),
        Some(784111777000.0)
    );
    assert_eq!(
        parse_http_date("1994-11-06T08:49:37.123Z"),
        Some(784111777123.0)
    );
    assert_eq!(
        parse_http_date("1994-11-06T08:49:37.123456789Z"),
        Some(784111777123.0)
    );
    assert_eq!(
        parse_http_date("1994-11-06T08:49:37+01:00"),
        Some(784108177000.0)
    );
    assert_eq!(parse_http_date("1994-11-06"), Some(784080000000.0));
    assert_eq!(parse_http_date("1994-11"), Some(783648000000.0));
    assert_eq!(parse_http_date("1994"), Some(757382400000.0));
    assert_eq!(
        parse_http_date("+002024-01-01T00:00:00Z"),
        Some(1704067200000.0)
    );
    assert_eq!(
        parse_http_date("2024-01-01T24:00:00Z"),
        Some(1704153600000.0)
    );
    assert_eq!(
        parse_http_date("2024-02-30T00:00:00Z"),
        Some(1709251200000.0)
    );
    assert_eq!(parse_http_date("2024-13-01T00:00:00Z"), None);
    assert_eq!(parse_http_date("1994-11-06T08:49:37.Z"), None);
    assert_eq!(parse_http_date("  2024-01-01T00:00:00Z  "), None);
}

// ---- MIME ----

#[test]
fn mime_lookup_matches_package() {
    assert_eq!(mime_type("/x/a.png"), "image/png");
    assert_eq!(mime_type("/x/FILE.PNG"), "image/png");
    assert_eq!(mime_type("/a/b.c/file"), "application/octet-stream");
    assert_eq!(mime_type("/a/.png"), "image/png");
    assert_eq!(mime_type("/x/archive.tar.gz"), "application/gzip");
    assert_eq!(mime_type("/x/a."), "application/octet-stream");
    assert_eq!(mime_type("/x/README"), "application/octet-stream");
    assert_eq!(mime_type("png"), "image/png");
    assert_eq!(mime_type("/x/x.JS"), "application/javascript");
    assert_eq!(mime_type("/x/y.html"), "text/html");
}

#[test]
fn content_type_appends_utf8_charset() {
    assert_eq!(content_type("/x/plain.txt"), "text/plain; charset=UTF-8");
    assert_eq!(content_type("/x/y.html"), "text/html; charset=UTF-8");
    assert_eq!(
        content_type("/x/x.JS"),
        "application/javascript; charset=UTF-8"
    );
    assert_eq!(content_type("/x/a.json"), "application/json; charset=UTF-8");
    assert_eq!(content_type("/x/a.png"), "image/png");
    assert_eq!(content_type("/x/a.bin"), "application/octet-stream");
}

// ---- content-disposition ----

#[test]
fn disposition_matches_package() {
    let case = |path: &str, expected: &str| {
        let bytes = attachment_disposition(path);
        assert_eq!(String::from_utf8(bytes).unwrap(), expected, "for {path}");
    };
    case("/tmp/plain.txt", "attachment; filename=\"plain.txt\"");
    case("/tmp/.hidden", "attachment; filename=\".hidden\"");
    case(
        "/x/a\"b\\c.json",
        "attachment; filename=\"a\\\"b\\\\c.json\"",
    );
    case(
        "/tmp/中文 文件.png",
        "attachment; filename=\"?? ??.png\"; filename*=UTF-8''%E4%B8%AD%E6%96%87%20%E6%96%87%E4%BB%B6.png",
    );
    case(
        "/tmp/emoji😀.bin",
        "attachment; filename=\"emoji??.bin\"; filename*=UTF-8''emoji%F0%9F%98%80.bin",
    );
    case(
        "/tmp/100%25.txt",
        "attachment; filename=\"100%25.txt\"; filename*=UTF-8''100%2525.txt",
    );
    case(
        "/x/tab\tname",
        "attachment; filename=\"tab?name\"; filename*=UTF-8''tab%09name",
    );
    case("/x/a;b.txt", "attachment; filename=\"a;b.txt\"");
    case("/x/star*.txt", "attachment; filename=\"star*.txt\"");
    case("/x/(paren).txt", "attachment; filename=\"(paren).txt\"");
    // U+0085 is not latin1-printable: '?' in the fallback, %C2%85 encoded.
    case(
        "/x/c1\u{85}.txt",
        "attachment; filename=\"c1?.txt\"; filename*=UTF-8''c1%C2%85.txt",
    );
    // 0xFF stays a single latin1 byte.
    let bytes = attachment_disposition("/x/\u{ff}.txt");
    assert_eq!(bytes, b"attachment; filename=\"\xff.txt\"".to_vec());
}

// ---- plan ----

fn plain_stat() -> FileStat {
    FileStat {
        size: 1000,
        mtime_ms: 1699999999123.4,
    }
}

fn names(headers: &[Header]) -> Vec<(&str, String)> {
    headers
        .iter()
        .map(|h| (h.name.as_str(), String::from_utf8(h.value.clone()).unwrap()))
        .collect()
}

/// The retired `express.static(public, { setHeaders })` hook for a `.apk`:
/// five `res.set` calls before send's defaults, measured against the real
/// mount. The hook's names win and keep their insertion order.
#[test]
fn plan_with_preset_lets_the_set_headers_hook_win() {
    let stat = FileStat {
        size: 6,
        mtime_ms: 1_700_000_000_000.0,
    };
    let preset = vec![
        Header::new("Content-Type", "application/vnd.android.package-archive"),
        Header::new(
            "Content-Disposition",
            "attachment; filename=\"multicc.apk\"",
        ),
        Header::new("Cache-Control", "no-store, no-cache, must-revalidate"),
        Header::new("Pragma", "no-cache"),
        Header::new("Expires", "0"),
    ];
    let plan = plan_with_preset("/p/multicc.apk", &stat, "GET", &no_headers, &preset);
    let SendPlan::File {
        status,
        headers,
        content_length,
        ..
    } = plan
    else {
        panic!("expected a file response");
    };
    assert_eq!(status, 200);
    assert_eq!(content_length, 6);
    assert_eq!(
        headers
            .iter()
            .map(|field| (
                field.name.as_str(),
                String::from_utf8_lossy(&field.value).into_owned()
            ))
            .collect::<Vec<_>>(),
        vec![
            (
                "Content-Type",
                "application/vnd.android.package-archive".to_string()
            ),
            (
                "Content-Disposition",
                "attachment; filename=\"multicc.apk\"".to_string()
            ),
            (
                "Cache-Control",
                "no-store, no-cache, must-revalidate".to_string()
            ),
            ("Pragma", "no-cache".to_string()),
            ("Expires", "0".to_string()),
            ("Accept-Ranges", "bytes".to_string()),
            ("Last-Modified", utc_string(1_700_000_000_000.0)),
            ("ETag", etag(&stat)),
            ("Content-Length", "6".to_string()),
        ]
    );
}

/// A preset `Accept-Ranges: none` suppresses both `206` partial slicing and
/// `416` range errors so clients always stream the complete representation.
#[test]
fn plan_with_preset_accept_ranges_none_ignores_range_header() {
    let stat = FileStat {
        size: 6,
        mtime_ms: 1_700_000_000_000.0,
    };
    let preset = vec![
        Header::new("Content-Type", "application/vnd.android.package-archive"),
        Header::new("Accept-Ranges", "none"),
    ];
    for range in ["bytes=0-2", "bytes=999-"] {
        let header = header_of(&[("range", range)]);
        let plan = plan_with_preset("/p/multicc.apk", &stat, "GET", &header, &preset);
        let SendPlan::File {
            status,
            headers,
            start,
            end,
            content_length,
            ..
        } = plan
        else {
            panic!("expected a full 200 file response for {range}");
        };
        assert_eq!(status, 200);
        assert_eq!(start, 0);
        assert_eq!(end, 5);
        assert_eq!(content_length, 6);
        assert_eq!(current_value(&headers, "Accept-Ranges"), "none");
        assert!(!already_set(&headers, "Content-Range"));
    }
}

/// A conditional request still reads the response's own ETag, and the 304
/// strip keeps the hook's non-content headers.
#[test]
fn plan_with_preset_keeps_the_hook_headers_on_304() {
    let stat = FileStat {
        size: 6,
        mtime_ms: 1_700_000_000_000.0,
    };
    let preset = vec![
        Header::new("Content-Type", "application/octet-stream"),
        Header::new("Content-Disposition", "attachment; filename=\"a.ipa\""),
        Header::new("Pragma", "no-cache"),
    ];
    let tag = etag(&stat);
    let header = header_of(&[("if-none-match", tag.as_str())]);
    let plan = plan_with_preset("/p/a.ipa", &stat, "GET", &header, &preset);
    let SendPlan::NotModified { status, headers } = plan else {
        panic!("expected a 304");
    };
    assert_eq!(status, 304);
    assert_eq!(
        headers
            .iter()
            .map(|field| field.name.as_str())
            .collect::<Vec<_>>(),
        vec![
            "Content-Disposition",
            "Pragma",
            "Accept-Ranges",
            "Cache-Control",
            "Last-Modified",
            "ETag"
        ]
    );
}

#[test]
fn plan_plain_get() {
    let got = plan("/tmp/plain.txt", &plain_stat(), "GET", &no_headers, false);
    let SendPlan::File {
        status,
        headers,
        start,
        end,
        content_length,
        head_only,
    } = got
    else {
        panic!("expected File");
    };
    assert_eq!(status, 200);
    assert_eq!(start, 0);
    assert_eq!(end, 999);
    assert_eq!(content_length, 1000);
    assert!(!head_only);
    assert_eq!(
        names(&headers),
        vec![
            ("Accept-Ranges", "bytes".to_string()),
            ("Cache-Control", "public, max-age=0".to_string()),
            ("Last-Modified", "Tue, 14 Nov 2023 22:13:19 GMT".to_string()),
            ("ETag", "W/\"3e8-18bcfe56493\"".to_string()),
            ("Content-Type", "text/plain; charset=UTF-8".to_string()),
            ("Content-Length", "1000".to_string()),
        ]
    );
}

#[test]
fn plan_head_has_no_body() {
    let SendPlan::File {
        status, head_only, ..
    } = plan("/tmp/plain.txt", &plain_stat(), "HEAD", &no_headers, false)
    else {
        panic!("expected File");
    };
    assert_eq!(status, 200);
    assert!(head_only);
}

#[test]
fn plan_download_puts_disposition_first() {
    let SendPlan::File { headers, .. } =
        plan("/tmp/plain.txt", &plain_stat(), "GET", &no_headers, true)
    else {
        panic!("expected File");
    };
    assert_eq!(headers[0].name, "Content-Disposition");
    assert_eq!(headers[0].value, b"attachment; filename=\"plain.txt\"");
}

#[test]
fn plan_dotfile_is_404_without_headers() {
    assert_eq!(
        plan("/tmp/.hidden", &plain_stat(), "GET", &no_headers, false),
        expect_error(404, vec![])
    );
    // The legacy rule only looks at the last path part.
    let SendPlan::File { status, .. } = plan(
        "/tmp/.dir/inside.txt",
        &plain_stat(),
        "GET",
        &no_headers,
        false,
    ) else {
        panic!("expected File");
    };
    assert_eq!(status, 200);
}

#[test]
fn plan_single_range() {
    let h = header_of(&[("range", "bytes=0-0")]);
    let SendPlan::File {
        status,
        headers,
        start,
        end,
        content_length,
        ..
    } = plan("/tmp/plain.txt", &plain_stat(), "GET", &h, false)
    else {
        panic!("expected File");
    };
    assert_eq!((status, start, end, content_length), (206, 0, 0, 1));
    assert_eq!(
        headers.last().map(|h| h.name.as_str()),
        Some("Content-Length")
    );
    assert_eq!(headers[5].name, "Content-Range");
    assert_eq!(headers[5].value, b"bytes 0-0/1000");
}

#[test]
fn plan_range_edges() {
    for (value, expect_416) in [
        ("bytes=-0", true),
        ("bytes=5-2", true),
        ("bytes=abc", true),
        ("bytes=-9999", true),
    ] {
        let h = header_of(&[("range", value)]);
        let SendPlan::Error { status, headers } =
            plan("/tmp/plain.txt", &plain_stat(), "GET", &h, false)
        else {
            panic!("expected Error for {value}");
        };
        assert_eq!(status, 416);
        assert_eq!(headers.last().unwrap().name, "Content-Range");
        assert_eq!(headers.last().unwrap().value, b"bytes */1000");
        assert!(expect_416);
    }
    // Syntactically ignored units and multiple ranges fall back to 200.
    for value in ["bytes = 1-2", "items=0-1", "bytes=0-1,4-5"] {
        let h = header_of(&[("range", value)]);
        let SendPlan::File { status, .. } = plan("/tmp/plain.txt", &plain_stat(), "GET", &h, false)
        else {
            panic!("expected File for {value}");
        };
        assert_eq!(status, 200);
    }
    // Overlapping ranges combine into one.
    let h = header_of(&[("range", "bytes=0-2,1-3")]);
    let SendPlan::File {
        status,
        content_length,
        end,
        ..
    } = plan("/tmp/plain.txt", &plain_stat(), "GET", &h, false)
    else {
        panic!("expected File");
    };
    assert_eq!((status, end, content_length), (206, 3, 4));
}

#[test]
fn plan_not_modified() {
    let h = header_of(&[("if-none-match", "W/\"3e8-18bcfe56493\"")]);
    let SendPlan::NotModified { status, headers } =
        plan("/tmp/plain.txt", &plain_stat(), "GET", &h, true)
    else {
        panic!("expected NotModified");
    };
    assert_eq!(status, 304);
    // Content-Type is stripped, Content-Disposition survives.
    assert_eq!(
        names(&headers),
        vec![
            (
                "Content-Disposition",
                "attachment; filename=\"plain.txt\"".to_string()
            ),
            ("Accept-Ranges", "bytes".to_string()),
            ("Cache-Control", "public, max-age=0".to_string()),
            ("Last-Modified", "Tue, 14 Nov 2023 22:13:19 GMT".to_string()),
            ("ETag", "W/\"3e8-18bcfe56493\"".to_string()),
        ]
    );
}

#[test]
fn plan_no_cache_forces_200() {
    let h = header_of(&[
        ("if-none-match", "W/\"3e8-18bcfe56493\""),
        ("cache-control", "no-cache"),
    ]);
    let SendPlan::File { status, .. } = plan("/tmp/plain.txt", &plain_stat(), "GET", &h, false)
    else {
        panic!("expected File");
    };
    assert_eq!(status, 200);
}

#[test]
fn plan_precondition_failure_is_412() {
    let h = header_of(&[("if-match", "\"bad\"")]);
    let SendPlan::Error { status, headers } =
        plan("/tmp/plain.txt", &plain_stat(), "GET", &h, true)
    else {
        panic!("expected Error");
    };
    assert_eq!(status, 412);
    assert_eq!(headers.len(), 6);
    assert_eq!(headers[5].name, "Content-Type");

    let h = header_of(&[("if-unmodified-since", "Mon, 13 Nov 2023 22:13:19 GMT")]);
    let SendPlan::Error { status, .. } = plan("/tmp/plain.txt", &plain_stat(), "GET", &h, false)
    else {
        panic!("expected Error");
    };
    assert_eq!(status, 412);
}

#[test]
fn plan_if_range() {
    let h = header_of(&[("range", "bytes=0-0"), ("if-range", "\"mismatch\"")]);
    let SendPlan::File { status, .. } = plan("/tmp/plain.txt", &plain_stat(), "GET", &h, false)
    else {
        panic!("expected File");
    };
    assert_eq!(status, 200);

    let h = header_of(&[
        ("range", "bytes=0-0"),
        ("if-range", "W/\"3e8-18bcfe56493\""),
    ]);
    let SendPlan::File { status, .. } = plan("/tmp/plain.txt", &plain_stat(), "GET", &h, false)
    else {
        panic!("expected File");
    };
    assert_eq!(status, 206);
}

#[test]
fn plan_empty_file() {
    let stat = FileStat {
        size: 0,
        mtime_ms: 1600000000500.0,
    };
    let SendPlan::File {
        status,
        end,
        content_length,
        ..
    } = plan("/tmp/empty.txt", &stat, "GET", &no_headers, false)
    else {
        panic!("expected File");
    };
    assert_eq!((status, end, content_length), (200, 0, 0));

    let h = header_of(&[("range", "bytes=0-")]);
    let SendPlan::Error { status, .. } = plan("/tmp/empty.txt", &stat, "GET", &h, false) else {
        panic!("expected Error");
    };
    assert_eq!(status, 416);
}
