use std::fs;
use std::io::{BufRead, BufReader, Read, Write};
use std::net::{Ipv4Addr, SocketAddr, TcpListener};
use std::thread;

use image::{Rgb, RgbImage, Rgba, RgbaImage};
use serde_json::Value;

use super::*;

// Shape published in BLOOMIN8's OpenAPI and used by its discovery integration.
const DEVICE_FIXTURE: &str = r#"{
    "name":"Living Room Canvas", "sn":" TEST-CANVAS-01 ", "bt_mac":"020000000001",
    "ms_code":"ARPO", "type":"warptrek", "version":"1.0.0", "screen_model":"EL073TF1",
    "width":480, "height":800, "battery":85, "sta_ip":"192.168.10.95",
    "image":"/gallerys/default/f1.jpg", "play_type":1
}"#;
const UPSTREAM: &str = "https://stillroom.example";
const TOKEN: &str = "test-only_frame-token";
const FUTURE: &str = "2099-11-01T10:30:00+02:00";

type TestResult = Result<(), Box<dyn std::error::Error>>;

#[test]
fn manual_hosts_are_only_private_ip_literals() -> TestResult {
    for ip in ["192.168.10.33", "10.40.2.3", "172.31.0.2"] {
        assert_eq!(endpoint(ip)?.to_string(), format!("{ip}:80"));
    }
    for invalid in [
        "http://192.168.10.33",
        "192.168.10.33:8080",
        "192.168.10.33/deviceInfo",
        "canvas.local",
        "127.0.0.1",
        "169.254.169.254",
        "100.100.100.200",
        "224.0.0.251",
        "198.18.0.1",
        "8.8.8.8",
        "[::ffff:192.168.10.33]",
    ] {
        assert!(endpoint(invalid).is_err(), "accepted {invalid}");
    }
    Ok(())
}

#[test]
fn identity_is_serial_not_address_or_name() -> TestResult {
    let candidate = |ip| -> Result<_, Box<dyn std::error::Error>> {
        Ok(serde_json::from_str::<DeviceInfo>(DEVICE_FIXTURE)?.verify(ip)?)
    };
    let (a, name) = candidate(Ipv4Addr::new(192, 168, 10, 3))?;
    let (b, _) = candidate(Ipv4Addr::new(192, 168, 10, 7))?;
    assert_eq!(a.id, "TEST-CANVAS-01");
    assert_eq!(a.id, b.id);
    assert_eq!(a.host, "192.168.10.3");
    assert_eq!(b.host, "192.168.10.7");
    assert_eq!(name, "Living Room Canvas");
    assert_eq!((a.width, a.height), (480, 800));
    assert_eq!(a.battery, Some(85));
    assert_eq!(a.version.as_deref(), Some("1.0.0"));
    assert_eq!(a.image.as_deref(), Some("/gallerys/default/f1.jpg"));
    Ok(())
}

#[test]
fn fallback_dimensions_and_vendor_signature() -> TestResult {
    let ip = Ipv4Addr::new(192, 168, 10, 7);
    let mut fixture: Value = serde_json::from_str(DEVICE_FIXTURE)?;
    let object = fixture.as_object_mut().ok_or("expected JSON object")?;
    object.remove("width");
    object.remove("height");
    object.remove("ms_code");
    let (fallback, _) = serde_json::from_value::<DeviceInfo>(fixture.clone())?.verify(ip)?;
    assert_eq!((fallback.width, fallback.height), (1200, 1600));
    fixture["width"] = json!(2160);
    fixture["height"] = json!(3060);
    let (large, _) = serde_json::from_value::<DeviceInfo>(fixture.clone())?.verify(ip)?;
    assert_eq!((large.width, large.height), (2160, 3060));
    fixture["height"] = json!(99999);
    assert!(
        serde_json::from_value::<DeviceInfo>(fixture)?
            .verify(ip)
            .is_err()
    );

    for fixture in [
        json!({"name":"BLOOMIN8 Canvas", "sn":"S123", "bt_mac":"020000000001"}),
        json!({"ms_code":"ARPO", "sn":"  ", "bt_mac":"020000000001"}),
        json!({"ms_code":"ARPO", "sn":"S123", "bt_mac":"none"}),
    ] {
        assert!(
            serde_json::from_value::<DeviceInfo>(fixture)?
                .verify(ip)
                .is_err()
        );
    }
    Ok(())
}

#[test]
fn optional_telemetry_and_gallery_paths_are_checked_independently() -> TestResult {
    let mut info: Value = serde_json::from_str(DEVICE_FIXTURE)?;
    info["battery"] = json!(0);
    info["version"] = json!({ "malformed": true });
    let ip = Ipv4Addr::new(192, 168, 0, 7);
    let (panel, _) = serde_json::from_value::<DeviceInfo>(info.clone())?.verify(ip)?;
    assert_eq!(panel.battery, Some(0));
    assert_eq!(panel.version, None);
    info["battery"] = json!(101);
    for bad_path in [
        "http://192.168.0.7/gallerys/default/f1.jpg",
        "//192.168.0.7/gallerys/default/f1.jpg",
        "/gallerys/../f1.jpg",
        "/gallerys/%2e%2e/f1.jpg",
        "/gallerys/default/f1.jpg?token=example",
        "/gallerys/default/private/f1.jpg",
    ] {
        info["image"] = json!(bad_path);
        let (panel, _) = serde_json::from_value::<DeviceInfo>(info.clone())?.verify(ip)?;
        assert_eq!(panel.battery, None);
        assert_eq!(panel.image, None);
    }
    Ok(())
}

#[test]
fn landscape_preview_is_small_rotated_and_stripped() -> TestResult {
    let stored = image::GrayImage::from_fn(400, 800, |x, _| {
        image::Luma([if x < 200 { 32 } else { 224 }])
    });
    let mut jpeg = Vec::new();
    JpegEncoder::new(&mut jpeg).encode_image(&stored)?;
    jpeg.splice(2..2, b"\xff\xfe\x00\x0csample-tag".iter().copied());
    let preview = preview_jpeg(jpeg, true).ok_or("expected landscape preview")?;
    assert!(!preview.windows(10).any(|window| window == b"sample-tag"));
    let image = image::load_from_memory(&preview)?.into_luma8();
    assert_eq!(image.dimensions(), (512, 256));
    assert!(image.get_pixel(256, 20)[0] > 200);
    assert!(image.get_pixel(256, 236)[0] < 55);
    Ok(())
}

#[test]
fn preview_rejects_jpeg_wider_than_supported_panels() -> TestResult {
    let too_wide = image::GrayImage::new(MAX_PANEL_DIMENSION + 1, 8);
    let mut jpeg = Vec::new();
    JpegEncoder::new(&mut jpeg).encode_image(&too_wide)?;
    assert!(preview_jpeg(jpeg, false).is_none());
    Ok(())
}

#[test]
fn settings_reject_invalid_tokens_and_wakes() {
    let too_long = "a".repeat(257);
    for token in ["", "token with spaces", "token/with/slashes", &too_long] {
        assert!(PullSettings::new(UPSTREAM, token, FUTURE).is_err());
    }
    for wake in ["2000-01-01T00:00:00Z", "2099-11-01T10:30:00"] {
        assert!(PullSettings::new(UPSTREAM, TOKEN, wake).is_err());
    }
}

#[test]
fn verifies_and_puts_the_documented_payload_directly() -> TestResult {
    let (listener, addr) = mock_listener()?;
    let mock = thread::spawn(move || -> Result<(), String> {
        let get = mock_response(&listener, "200 OK", "", DEVICE_FIXTURE)?;
        assert_eq!(get.0, "GET /deviceInfo HTTP/1.1");
        let put = mock_response(&listener, "200 OK", "", r#"{"upstream_on":true}"#)?;
        assert_eq!(put.0, "PUT /upstream/pull_settings HTTP/1.1");
        assert_eq!(
            put.1,
            json!({
                "upstream_on": true,
                "upstream_url": UPSTREAM,
                "token": TOKEN,
                "cron_time": "2099-11-01T08:30:00Z"
            })
        );
        Ok(())
    });
    provision_at(addr, "TEST-CANVAS-01", UPSTREAM, TOKEN, FUTURE)?;
    mock.join().map_err(|_| "mock canvas thread panicked")??;
    Ok(())
}

#[test]
fn changed_serial_and_redirects_prevent_enrollment() -> TestResult {
    let (listener, addr) = mock_listener()?;
    let mock = thread::spawn(move || mock_response(&listener, "200 OK", "", DEVICE_FIXTURE));
    let result = provision_at(addr, "different-serial", UPSTREAM, TOKEN, FUTURE);
    mock.join().map_err(|_| "mock canvas thread panicked")??;
    assert!(
        matches!(&result, Err(err) if err.contains("serial at this address changed")),
        "unexpected enrollment result: {result:?}"
    );

    let (listener, addr) = mock_listener()?;
    let mock = thread::spawn(move || {
        mock_response(
            &listener,
            "302 Found",
            &format!("Location: http://{addr}/elsewhere\r\n"),
            "",
        )
    });
    let result = verify_at(&device_agent(), addr);
    mock.join().map_err(|_| "mock canvas thread panicked")??;
    assert!(
        matches!(&result, Err(err) if err.contains("HTTP 302")),
        "unexpected redirect result: {result:?}"
    );
    Ok(())
}

#[test]
fn landscape_file_contains_clockwise_pixels_and_fills_panel_in_baseline_jpeg() -> TestResult {
    let dir = tempfile::tempdir()?;
    let source = dir.path().join("from-worker.png");
    let out = dir.path().join("frames/photo_L.jpg");
    let photo = photo();
    photo.save(&source)?;
    let crop = cover_crop(photo.dimensions(), (120, 180), "landscape", &[])?;
    render(&source, &out, 120, 180, "landscape", crop, false)?;
    let bytes = fs::read(&out)?;
    // Baseline SOF0, 8-bit precision, 180 rows, 120 columns, 3 components.
    let sof = bytes
        .windows(10)
        .find(|marker| marker.starts_with(&[0xff, 0xc0]))
        .ok_or("expected baseline SOF0 marker")?;
    assert_eq!(sof[4..], [8, 0, 180, 0, 120, 3]);
    let stored = image::load_from_memory(&bytes)?.into_rgb8();
    assert_eq!(stored.dimensions(), (120, 180));
    let displayed = image::imageops::rotate270(&stored);
    assert_color(*displayed.get_pixel(30, 2), [200, 30, 30]);
    assert_color(*displayed.get_pixel(30, 117), [200, 30, 30]);
    assert_color(*displayed.get_pixel(150, 2), [30, 185, 40]);
    assert_color(*displayed.get_pixel(150, 117), [30, 185, 40]);

    // Repeated requests serve the completed cache entry without reading the source again.
    fs::remove_file(&source)?;
    render(&source, &out, 120, 180, "landscape", crop, false)?;
    assert_eq!(fs::read(out)?, bytes);
    Ok(())
}

#[test]
fn normalized_raster_is_not_reoriented_and_metadata_is_stripped() -> TestResult {
    let dir = tempfile::tempdir()?;
    let source = dir.path().join("worker.jpg");
    let out = dir.path().join("worker_P.jpg");
    let photo = photo();
    photo.save(&source)?;
    let crop = cover_crop(photo.dimensions(), (120, 180), "portrait", &[])?;
    let mut jpeg = fs::read(&source)?;
    // Simulate normalized pixels with a stale EXIF Orientation = 6 (rotate 90° CW).
    jpeg.splice(
        2..2,
        [
            0xff, 0xe1, 0, 34, b'E', b'x', b'i', b'f', 0, 0, b'I', b'I', 42, 0, 8, 0, 0, 0, 1, 0,
            0x12, 0x01, 3, 0, 1, 0, 0, 0, 6, 0, 0, 0, 0, 0, 0, 0,
        ],
    );
    fs::write(&source, jpeg)?;
    render(&source, &out, 120, 180, "portrait", crop, false)?;
    let pixels = image::open(&out)?.into_rgb8();
    assert_color(*pixels.get_pixel(15, 90), [200, 30, 30]);
    assert_color(*pixels.get_pixel(105, 90), [30, 185, 40]);
    assert_color(*pixels.get_pixel(15, 0), [200, 30, 30]);
    assert!(!fs::read(out)?.windows(6).any(|p| p == b"Exif\0\0"));
    Ok(())
}

#[test]
fn transparent_png_is_composited_over_white_and_failed_output_not_cached() -> TestResult {
    let dir = tempfile::tempdir()?;
    let source = dir.path().join("cropped.png");
    let out = dir.path().join("cropped_P.jpg");
    let photo = RgbaImage::from_fn(120, 180, |x, _| {
        if x < 60 {
            Rgba([0, 0, 0, 0])
        } else {
            Rgba([0, 0, 0, 128])
        }
    });
    let crop = cover_crop(photo.dimensions(), (120, 180), "portrait", &[])?;
    fs::write(&source, b"unfinished copy")?;
    assert!(render(&source, &out, 120, 180, "portrait", crop, false).is_err());
    assert!(!out.exists());
    photo.save(&source)?;
    assert!(render(&source, &out, 120, 180, "landscape", crop, false).is_err());
    assert!(render(&source, &out, 0, 180, "portrait", crop, false).is_err());
    render(&source, &out, 120, 180, "portrait", crop, false)?;
    let pixels = image::open(out)?.into_rgb8();
    assert_color(*pixels.get_pixel(30, 90), [255, 255, 255]);
    assert_color(*pixels.get_pixel(90, 90), [127, 127, 127]);
    Ok(())
}

#[test]
fn review_portrait_has_context_and_slides_inside_the_source_edges() -> TestResult {
    let dir = tempfile::tempdir()?;
    let source = dir.path().join("source.jpg");
    RgbImage::from_fn(640, 480, |x, y| {
        if x >= 624 && y >= 464 {
            Rgb([30, 60, 200])
        } else if x >= 511 && y >= 351 {
            Rgb([30, 185, 40])
        } else {
            Rgb([200, 30, 30])
        }
    })
    .save(&source)?;
    let load = |rect| -> Result<RgbImage, Box<dyn std::error::Error>> {
        let jpeg = render_portrait(File::open(&source)?, rect)?;
        Ok(image::load_from_memory_with_format(&jpeg, ImageFormat::Jpeg)?.into_rgb8())
    };
    let edge = load(CropRect {
        x: 0.85,
        y: 0.88,
        w: 0.14,
        h: 0.12,
    })?;
    assert_eq!(edge.dimensions(), (129, 129));
    assert_color(*edge.get_pixel(10, 10), [30, 185, 40]);
    assert_color(*edge.get_pixel(120, 120), [30, 60, 200]);
    let large = load(CropRect {
        x: 0.0,
        y: 0.0,
        w: 1.0,
        h: 1.0,
    })?;
    assert_eq!(large.dimensions(), (320, 320));
    let tiny = load(CropRect {
        x: 0.2,
        y: 0.2,
        w: 0.02,
        h: 0.02,
    })?;
    assert_eq!(tiny.dimensions(), (18, 18));
    Ok(())
}

#[test]
fn review_portrait_rejects_non_jpeg_or_oversized_sources() -> TestResult {
    let dir = tempfile::tempdir()?;
    let source = dir.path().join("source.jpg");
    let rect = CropRect {
        x: 0.2,
        y: 0.2,
        w: 0.2,
        h: 0.2,
    };
    image::GrayImage::new(8, 8).save_with_format(&source, ImageFormat::Png)?;
    assert!(render_portrait(File::open(&source)?, rect).is_err());
    image::GrayImage::new(2561, 8).save(&source)?;
    assert!(render_portrait(File::open(&source)?, rect).is_err());
    Ok(())
}

#[test]
fn smart_enhance_gives_central_shadows_more_weight() -> TestResult {
    let patch = |start, color, background| {
        let square = start..start + 32;
        RgbImage::from_fn(256, 256, |x, y| {
            if square.contains(&x) && square.contains(&y) {
                Rgb(color)
            } else {
                Rgb([background; 3])
            }
        })
    };
    // Same histogram, opposite sides of the darkness threshold.
    assert!(smart_enhance::analyze(&patch(0, [32; 3], 160)).is_none());
    let mut center = patch(96, [32; 3], 160);
    let curve = smart_enhance::analyze(&center).ok_or("expected central shadow lift")?;
    curve.apply(&mut center);
    assert_eq!(center[(100, 100)], Rgb([43; 3]));
    assert_eq!(center[(0, 0)], Rgb([167; 3]));

    assert!(smart_enhance::analyze(&patch(96, [32, 0, 0], 160)).is_none());
    assert!(smart_enhance::analyze(&patch(96, [32; 3], 220)).is_none());
    Ok(())
}

#[test]
fn smart_enhance_lifts_shadows_without_rewriting_bright_photos_or_the_library() -> TestResult {
    let dir = tempfile::tempdir()?;
    let source = dir.path().join("thumb.jpg");
    let out = dir.path().join("delivery_P.jpg");
    let photo = RgbImage::from_fn(160, 240, |x, _| match x {
        0..32 => Rgb([0; 3]),
        32..64 => Rgb([50; 3]),
        64..128 => Rgb([85, 40, 35]),
        _ => Rgb([240; 3]),
    });
    photo.save(&source)?;
    let original = fs::read(&source)?;
    let preview = enhanced_thumbnail(File::open(&source)?, &source)?;
    let pixels = image::load_from_memory(&preview)?.into_rgb8();
    assert_color(pixels[(16, 120)], [13; 3]);
    assert_color(pixels[(48, 120)], [62; 3]);
    assert_color(pixels[(96, 120)], [94, 56, 54]);
    assert_color(pixels[(144, 120)], [241; 3]);
    let crop = cover_crop(photo.dimensions(), photo.dimensions(), "portrait", &[])?;
    render(&source, &out, 160, 240, "portrait", crop, true)?;
    assert_eq!(fs::read(out)?, preview);
    assert_eq!(fs::read(&source)?, original);

    for level in [155, 225] {
        let bright = RgbImage::from_fn(160, 240, |x, _| Rgb([if x < 4 { 25 } else { level }; 3]));
        bright.save(&source)?;
        assert_eq!(
            enhanced_thumbnail(File::open(&source)?, &source)?,
            fs::read(&source)?
        );
    }
    Ok(())
}

#[test]
fn cover_keeps_the_cluster_of_faces_whole_instead_of_averaging_in_the_outlier() -> TestResult {
    let face = |x| CropSubject {
        rect: CropRect {
            x,
            y: 0.3,
            w: 0.08,
            h: 0.16,
        },
        face: true,
        named: false,
        cat_head: None,
    };
    let crop = cover_crop(
        (180, 90),
        (120, 180),
        "portrait",
        &[face(0.02), face(0.55), face(0.77)],
    )?;
    assert!(crop.x <= 0.55 && crop.x + crop.w >= 0.85, "{crop:?}");
    Ok(())
}

#[test]
fn landscape_cover_centers_on_an_oversized_subject_and_ignores_invalid_boxes() -> TestResult {
    let face = |y| CropSubject {
        rect: CropRect {
            x: 0.15,
            y,
            w: 0.7,
            h: 0.55,
        },
        face: true,
        named: false,
        cat_head: None,
    };
    let cat = CropSubject {
        rect: CropRect {
            x: 0.3,
            y: 0.05,
            w: 0.4,
            h: 0.2,
        },
        face: false,
        named: false,
        cat_head: None,
    };
    let crop = cover_crop(
        (120, 240),
        (120, 180),
        "landscape",
        &[face(0.42), cat, face(f64::NAN)],
    )?;
    assert!((crop.y + crop.h / 2.0 - 0.695).abs() < 1e-9, "{crop:?}");
    let centered = cover_crop((120, 240), (120, 180), "landscape", &[face(f64::NAN)])?;
    assert!(
        (centered.y + centered.h / 2.0 - 0.5).abs() < 1e-9,
        "{centered:?}"
    );
    Ok(())
}

fn photo() -> RgbImage {
    RgbImage::from_fn(180, 90, |x, _| {
        if x < 90 {
            Rgb([200, 30, 30])
        } else {
            Rgb([30, 185, 40])
        }
    })
}

fn assert_color(actual: Rgb<u8>, expected: [u8; 3]) {
    assert!(
        actual
            .0
            .iter()
            .zip(expected)
            .all(|(&a, b)| a.abs_diff(b) <= 8),
        "did not expect pixel {actual:?} (target {expected:?})"
    );
}

fn mock_listener() -> Result<(TcpListener, SocketAddrV4), Box<dyn std::error::Error>> {
    let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0))?;
    listener.set_nonblocking(true)?;
    let SocketAddr::V4(addr) = listener.local_addr()? else {
        return Err("expected IPv4 socket".into());
    };
    Ok((listener, addr))
}

fn mock_response(
    listener: &TcpListener,
    status: &str,
    extra_headers: &str,
    body: &str,
) -> Result<(String, Value), String> {
    let elapsed = Instant::now();
    let mut stream = loop {
        match listener.accept() {
            Ok((stream, _)) => break stream,
            Err(err)
                if err.kind() == std::io::ErrorKind::WouldBlock
                    && elapsed.elapsed() < HTTP_TIMEOUT =>
            {
                thread::sleep(Duration::from_millis(5));
            }
            Err(err) => return Err(format!("expected a LAN HTTP request: {err}")),
        }
    };
    // Accepted sockets can inherit the listener's nonblocking flag on BSD/macOS.
    stream
        .set_nonblocking(false)
        .map_err(|err| err.to_string())?;
    stream
        .set_read_timeout(Some(HTTP_TIMEOUT))
        .map_err(|err| err.to_string())?;
    let mut reader = BufReader::new(&mut stream);
    let mut headline = String::new();
    reader
        .read_line(&mut headline)
        .map_err(|err| err.to_string())?;
    let mut len = 0;
    loop {
        let mut line = String::new();
        let read = reader.read_line(&mut line).map_err(|err| err.to_string())?;
        if read == 0 || line == "\r\n" {
            break;
        }
        if let Some((key, value)) = line.split_once(':')
            && key.eq_ignore_ascii_case("content-length")
        {
            len = value
                .trim()
                .parse::<usize>()
                .map_err(|err| err.to_string())?;
        }
    }
    let mut request_body = vec![0; len];
    reader
        .read_exact(&mut request_body)
        .map_err(|err| err.to_string())?;
    write!(stream, "HTTP/1.1 {status}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n{extra_headers}\r\n{body}", body.len()).map_err(|err| err.to_string())?;
    let json = if request_body.is_empty() {
        Value::Null
    } else {
        serde_json::from_slice(&request_body).map_err(|err| err.to_string())?
    };
    Ok((headline.trim_end().to_owned(), json))
}
