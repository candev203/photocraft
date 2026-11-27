use std::io::{BufRead, BufReader, Read, Write};
use std::net::TcpListener;
use std::sync::Mutex;

use craft_ai_core::{CapabilityId, InputRole, JobId, JobSnapshot, JobState, ModelId, ModelInfo, Payload, Provider, Request, SecretString};
use serde_json::{Value, json};

use super::*;

/// A PNG's signature and header, `w`×`h` (enough for the route to read its size).
fn png(w: u32, h: u32) -> Vec<u8> {
    let mut v = b"\x89PNG\r\n\x1a\n\x00\x00\x00\x0dIHDR".to_vec();
    v.extend_from_slice(&w.to_be_bytes());
    v.extend_from_slice(&h.to_be_bytes());
    v.extend_from_slice(&[8, 6, 0, 0, 0, 0, 0, 0, 0]);
    v
}

fn fill(prompt: &str, w: u32, h: u32) -> Request {
    Request::new(CapabilityId::parse("image.inpaint").unwrap())
        .with_input(InputRole::Source, Payload::inline("image/png", png(w, h)).unwrap())
        .with_input(InputRole::Mask, Payload::inline("image/png", png(w, h)).unwrap())
        .with_input(InputRole::Prompt, Payload::text(prompt))
}

/// The shared adapter's stand-in: it records what reached it.
#[derive(Default)]
struct Inner {
    submitted: Mutex<Vec<String>>,
}

impl Provider for Inner {
    fn models(&self) -> Result<Vec<ModelInfo>, AiError> {
        Ok(Vec::new())
    }
    fn submit(&self, model: &ModelId, _: &Request) -> Result<JobId, AiError> {
        self.submitted.lock().unwrap().push(model.as_str().to_owned());
        Ok(JobId::new("inner-1").unwrap())
    }
    fn poll(&self, _: &JobId) -> Result<JobSnapshot, AiError> {
        Ok(JobSnapshot::new(JobState::Succeeded))
    }
    fn cancel(&self, _: &JobId) -> Result<(), AiError> {
        Ok(())
    }
}

/// A server on this computer that answers one request with `status` and `reply`, and hands back
/// the request line, its headers and its body.
fn server(status: u16, reply: Value) -> (String, std::thread::JoinHandle<(String, Vec<String>, Value)>) {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let base = format!("http://{}/v1", listener.local_addr().unwrap());
    let handle = std::thread::spawn(move || {
        let (stream, _) = listener.accept().unwrap();
        let mut reader = BufReader::new(stream.try_clone().unwrap());
        let mut line = String::new();
        reader.read_line(&mut line).unwrap();
        let mut headers = Vec::new();
        loop {
            let mut h = String::new();
            reader.read_line(&mut h).unwrap();
            if h.trim().is_empty() {
                break;
            }
            headers.push(h.trim().to_owned());
        }
        let len: usize = headers.iter().find_map(|h| h.to_ascii_lowercase().strip_prefix("content-length:").map(|v| v.trim().parse().unwrap())).unwrap_or(0);
        let mut body = vec![0; len];
        reader.read_exact(&mut body).unwrap();
        let text = reply.to_string();
        let mut out = stream;
        write!(out, "HTTP/1.1 {status} X\r\ncontent-type: application/json\r\ncontent-length: {}\r\nconnection: close\r\n\r\n{text}", text.len()).unwrap();
        (line.trim().to_owned(), headers, serde_json::from_slice(&body).unwrap_or(Value::Null))
    });
    (base, handle)
}

fn relay(base: &str, key: Option<&str>) -> (Arc<Inner>, Relay) {
    let inner = Arc::new(Inner::default());
    let r = Relay { inner: inner.clone(), sender: Sender::new(base.to_owned(), key.map(SecretString::new)) };
    (inner, r)
}

/// Polls `job` until its call is back (the call is out on its own thread), at most 10 s.
fn settled(r: &Relay, job: &JobId) -> JobSnapshot {
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(10);
    loop {
        let snap = r.poll(job).unwrap();
        if !matches!(snap.state, JobState::Running { .. } | JobState::Queued) || std::time::Instant::now() >= deadline {
            return snap;
        }
        std::thread::sleep(std::time::Duration::from_millis(5));
    }
}

/// Two fills sent to a server that answers neither until both have arrived: sent one after
/// another, the first would wait forever for the second.
#[test]
fn the_variations_of_a_fill_are_out_at_the_same_time() {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let base = format!("http://{}/v1", listener.local_addr().unwrap());
    let reply = json!({"data": [{"b64_json": base64_encode(&png(4, 4))}]}).to_string();
    let srv = std::thread::spawn(move || {
        listener.set_nonblocking(true).unwrap();
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
        let mut streams = Vec::new();
        while streams.len() < 2 && std::time::Instant::now() < deadline {
            match listener.accept() {
                Ok((s, _)) => streams.push(s),
                Err(_) => std::thread::sleep(std::time::Duration::from_millis(5)),
            }
        }
        let arrived = streams.len();
        for stream in streams {
            stream.set_nonblocking(false).unwrap();
            let mut reader = BufReader::new(stream.try_clone().unwrap());
            let mut len = 0;
            loop {
                let mut h = String::new();
                reader.read_line(&mut h).unwrap();
                if h.trim().is_empty() {
                    break;
                }
                if let Some(v) = h.to_ascii_lowercase().strip_prefix("content-length:") {
                    len = v.trim().parse().unwrap();
                }
            }
            reader.read_exact(&mut vec![0; len]).unwrap();
            let mut out = stream;
            write!(out, "HTTP/1.1 200 OK\r\ncontent-type: application/json\r\ncontent-length: {}\r\nconnection: close\r\n\r\n{reply}", reply.len()).unwrap();
        }
        arrived
    });
    let (_, r) = relay(&base, None);
    let model = ModelId::new("doubao-seedream-4-0-250828").unwrap();
    let jobs = [r.submit(&model, &fill("x", 64, 64)).unwrap(), r.submit(&model, &fill("x", 64, 64)).unwrap()];
    for job in &jobs {
        assert!(matches!(r.poll(job).unwrap().state, JobState::Running { .. }), "a poll never waits for the call");
    }
    assert_eq!(srv.join().unwrap(), 2, "both calls were out together");
    for job in &jobs {
        let snap = settled(&r, job);
        assert_eq!(snap.state, JobState::Succeeded);
        assert_eq!(snap.outputs().count(), 1);
    }
}

#[test]
fn routes_are_chosen_by_the_models_maker() {
    assert_eq!(fill_route("gpt-image-1.5"), Route::Edits);
    assert_eq!(fill_route("dall-e-2"), Route::Edits);
    assert_eq!(fill_route("doubao-seedream-5-0-pro-260628"), Route::Seedream);
    assert_eq!(fill_route("doubao-seedream-4-5-251128"), Route::Seedream);
    assert_eq!(fill_route("doubao-seedream-3-0-t2i-250415"), Route::None, "words only");
    for id in ["gemini-3-pro-image", "gemini-3.1-flash-image-preview", "gemini-nano-banana-2.1"] {
        assert_eq!(fill_route(id), Route::Gemini, "{id}");
    }
    for id in [
        "qwen-image-max",
        "grok-imagine-image",
        "flux-kontext-pro",
        "wan2.7-image-pro",
        "kling-omni-image",
    ] {
        assert_eq!(fill_route(id), Route::Generations, "{id}");
    }
    // Words only, video, chat and Midjourney's own task API: no route.
    for id in ["imagen-4.0-generate", "grok-imagine-video", "wan2.6-i2v", "kling-omni-video", "gemini-3-pro-preview", "qwen3.8-max", "mj_imagine", "flux-pro"] {
        assert_eq!(fill_route(id), Route::None, "{id}");
    }
}

#[test]
fn another_makers_fill_asks_for_no_size_or_watermark() {
    let v = body("qwen-image-max", Route::Generations, &fill("Remove the cup", 1536, 1024)).unwrap();
    assert_eq!(v["model"], "qwen-image-max");
    assert_eq!(v["response_format"], "b64_json");
    assert!(v["image"].as_str().unwrap().starts_with("data:image/png;base64,"));
    assert!(v.get("size").is_none() && v.get("watermark").is_none(), "{v}");
    assert_eq!(v.as_object().unwrap().len(), 4);
}

#[test]
fn a_seedream_fill_is_sent_as_json_with_the_picture_inline_and_asks_for_it_back() {
    let v = body("doubao-seedream-4-0-250828", Route::Seedream, &fill("Remove the cup", 1536, 1024)).unwrap();
    assert_eq!(v["model"], "doubao-seedream-4-0-250828");
    assert_eq!(v["response_format"], "b64_json", "a link is never asked for");
    assert_eq!(v["watermark"], false);
    let prompt = v["prompt"].as_str().unwrap();
    assert!(prompt.starts_with("Remove the cup") && prompt.ends_with(WHERE), "{prompt}");
    let image = v["image"].as_str().unwrap();
    assert!(image.starts_with("data:image/png;base64,"), "one picture, not a list: {image}");
    // The mask is not sent: the route takes none.
    assert_eq!(v.as_object().unwrap().len(), 6);
    let (w, h) = v["size"].as_str().unwrap().split_once('x').map(|(a, b)| (a.parse::<u32>().unwrap(), b.parse::<u32>().unwrap())).unwrap();
    assert!((f64::from(w) / f64::from(h) - 1.5).abs() < 0.01, "{w}x{h} keeps the shape");
}

#[test]
fn references_go_with_the_source_as_a_list() {
    let r = fill("Put this lamp there", 1024, 1024).with_input(InputRole::Reference, Payload::inline("image/png", png(64, 64)).unwrap());
    let v = body("doubao-seedream-4-5-251128", Route::Seedream, &r).unwrap();
    assert_eq!(v["image"].as_array().map(Vec::len), Some(2));
}

#[test]
fn a_request_with_nothing_usable_is_refused_before_anything_is_sent() {
    let no_prompt = Request::new(CapabilityId::parse("image.inpaint").unwrap()).with_input(InputRole::Source, Payload::inline("image/png", png(8, 8)).unwrap());
    assert!(body("doubao-seedream-4-0-250828", Route::Seedream, &no_prompt).is_err());
    let no_picture = Request::new(CapabilityId::parse("image.inpaint").unwrap()).with_input(InputRole::Prompt, Payload::text("x"));
    assert!(body("doubao-seedream-4-0-250828", Route::Seedream, &no_picture).is_err());
    let not_a_picture = Request::new(CapabilityId::parse("image.inpaint").unwrap())
        .with_input(InputRole::Source, Payload::inline("image/png", b"not a png".to_vec()).unwrap())
        .with_input(InputRole::Prompt, Payload::text("x"));
    assert!(body("doubao-seedream-4-0-250828", Route::Seedream, &not_a_picture).is_err());
}

#[test]
fn every_size_asked_for_is_one_the_route_takes() {
    for (w, h) in [(1, 1), (1024, 1024), (1536, 1024), (1024, 1536), (2048, 512), (100_000, 1), (1, 100_000), (0, 0), (u32::MAX, u32::MAX)] {
        let (rw, rh) = request_size((w, h));
        let px = u64::from(rw) * u64::from(rh);
        assert!((MIN_PIXELS..=10_404_496).contains(&px), "{w}x{h} asks for {rw}x{rh}");
        assert!(rw % 8 == 0 && rh % 8 == 0);
        let ratio = f64::from(rw) / f64::from(rh);
        assert!((1.0 / 16.5..=16.5).contains(&ratio), "{w}x{h} asks for {rw}x{rh}");
    }
}

#[test]
fn a_reply_gives_its_pictures_and_a_link_or_nothing_is_an_error() {
    let ok = json!({"data": [{"b64_json": base64_encode(&png(4, 4))}]});
    let out = pictures(&ok).unwrap();
    assert!(matches!(&out[0].payload, Payload::Inline { media_type, .. } if media_type.as_str() == "image/png"));
    assert!(pictures(&json!({"data": [{"url": "https://example.com/a.png"}]})).unwrap_err().message.contains("link"));
    assert!(pictures(&json!({"data": []})).is_err());
    assert!(pictures(&json!({"data": [{"b64_json": "!!!"}]})).is_err());
    assert!(pictures(&json!({"data": [{"b64_json": base64_encode(b"text")}]})).is_err());
    let said = pictures(&json!({"error": {"message": "model busy"}})).unwrap_err();
    assert!(said.message.contains("model busy"));
}

#[test]
fn a_failed_call_is_told_apart_by_its_status_and_words() {
    let e = |status, reply: Value| status_error(status, Some(&reply)).kind;
    assert_eq!(e(401, json!({})), ErrorKind::Auth);
    assert_eq!(e(429, json!({"error": {"message": "slow down"}})), ErrorKind::RateLimited);
    assert_eq!(e(429, json!({"error": {"message": "用户额度不足"}})), ErrorKind::Quota);
    assert_eq!(e(400, json!({"error": {"message": "bad size"}})), ErrorKind::InvalidRequest);
    assert_eq!(e(503, json!("down")), ErrorKind::Provider);
    let m = status_error(400, Some(&json!({"error": {"message": "the size is too small"}}))).message;
    assert!(m.contains("400") && m.contains("the size is too small"), "{m}");
}

#[test]
fn only_a_fill_on_a_seedream_model_leaves_the_shared_adapter() {
    let (inner, r) = relay("https://relay.invalid/v1", None);
    r.submit(&ModelId::new("gpt-image-1").unwrap(), &fill("x", 8, 8)).unwrap();
    let chat = Request::new(CapabilityId::parse("text.complete").unwrap()).with_input(InputRole::Prompt, Payload::text("hi"));
    r.submit(&ModelId::new("doubao-seedream-4-0-250828").unwrap(), &chat).unwrap();
    assert_eq!(*inner.submitted.lock().unwrap(), ["gpt-image-1", "doubao-seedream-4-0-250828"]);
    let job = r.submit(&ModelId::new("doubao-seedream-4-0-250828").unwrap(), &fill("x", 8, 8)).unwrap();
    assert!(r.sender.owns(&job));
    assert_eq!(inner.submitted.lock().unwrap().len(), 2, "the Seedream fill stayed here");
    assert!(!r.sender.owns(&JobId::new("inner-1").unwrap()));
}

#[test]
fn a_fill_on_a_picture_model_with_no_route_is_refused_before_anything_is_sent() {
    let (inner, r) = relay("https://relay.invalid/v1", None);
    let e = r.submit(&ModelId::new("grok-imagine-video").unwrap(), &fill("x", 8, 8)).unwrap_err();
    assert_eq!(e.kind, ErrorKind::Unsupported);
    assert!(e.message.contains("Seedream"), "{}", e.message);
    assert!(inner.submitted.lock().unwrap().is_empty());
}

#[test]
fn a_seedream_fill_is_sent_once_to_the_connections_address_with_its_key_and_comes_back_inline() {
    let (base, srv) = server(200, json!({"data": [{"b64_json": base64_encode(&png(4, 4))}]}));
    let (_, r) = relay(&base, Some("sk-test-123"));
    let job = r.submit(&ModelId::new("doubao-seedream-5-0-pro-260628").unwrap(), &fill("Remove the text", 1024, 1024)).unwrap();
    let snap = settled(&r, &job);
    assert_eq!(snap.state, JobState::Succeeded);
    assert_eq!(snap.outputs().count(), 1);
    let (line, headers, sent) = srv.join().unwrap();
    assert_eq!(line, "POST /v1/images/generations HTTP/1.1");
    assert!(headers.iter().any(|h| h == "authorization: Bearer sk-test-123" || h == "Authorization: Bearer sk-test-123"), "{headers:?}");
    assert_eq!(sent["model"], "doubao-seedream-5-0-pro-260628");
    // Polled again: the same end, and nothing sent twice (the server took one request).
    let again = r.poll(&job).unwrap();
    assert_eq!(again.state, JobState::Succeeded);
    assert_eq!(again.outputs().count(), 0);
}

#[test]
fn a_refused_seedream_fill_says_why_without_the_key() {
    let (base, srv) = server(400, json!({"error": {"message": "bad request for key sk-test-123"}}));
    let (_, r) = relay(&base, Some("sk-test-123"));
    let job = r.submit(&ModelId::new("doubao-seedream-4-0-250828").unwrap(), &fill("x", 64, 64)).unwrap();
    let snap = settled(&r, &job);
    let JobState::Failed { error } = snap.state else { panic!("{:?}", snap.state) };
    assert_eq!(error.kind, ErrorKind::InvalidRequest);
    assert!(error.message.contains("bad request") && !error.message.contains("sk-test-123"), "{}", error.message);
    srv.join().unwrap();
}

#[test]
fn a_cancelled_seedream_fill_is_never_sent() {
    let (_, r) = relay("https://relay.invalid/v1", None);
    let job = r.submit(&ModelId::new("doubao-seedream-4-0-250828").unwrap(), &fill("x", 8, 8)).unwrap();
    r.cancel(&job).unwrap();
    assert_eq!(r.poll(&job).unwrap().state, JobState::Cancelled);
}

#[test]
fn a_connection_without_an_address_is_refused() {
    let (_, r) = relay("  ", None);
    assert!(r.submit(&ModelId::new("doubao-seedream-4-0-250828").unwrap(), &fill("x", 8, 8)).is_err());
}

#[test]
fn finished_jobs_make_room_for_new_ones() {
    let (_, r) = relay("https://relay.invalid/v1", None);
    for _ in 0..MAX_JOBS * 2 {
        let job = r.submit(&ModelId::new("doubao-seedream-4-0-250828").unwrap(), &fill("x", 8, 8)).unwrap();
        r.cancel(&job).unwrap();
    }
    assert!(r.sender.jobs.lock().unwrap().len() <= MAX_JOBS);
}

/// A `generateContent` reply holding `png` as its picture.
fn gemini_reply(png: &[u8]) -> Value {
    json!({"candidates": [{"content": {"role": "model", "parts": [{"text": "Here it is."}, {"inlineData": {"mimeType": "image/png", "data": base64_encode(png)}}]}, "finishReason": "STOP"}]})
}

/// A new-api relay refuses a Gemini image model at `/images/generations` ("not supported model
/// for image generation"), so a Gemini fill goes to Gemini's own route beside the relay's `/v1`.
#[test]
fn a_gemini_fill_on_a_relay_goes_to_generate_content_with_its_key_and_comes_back_inline() {
    let (base, srv) = server(200, gemini_reply(&png(4, 4)));
    let (inner, r) = relay(&base, Some("sk-test-123"));
    let job = r.submit(&ModelId::new("gemini-3.1-flash-image-preview").unwrap(), &fill("Remove the text", 1536, 1024)).unwrap();
    assert!(r.sender.owns(&job));
    let snap = settled(&r, &job);
    assert_eq!(snap.state, JobState::Succeeded);
    assert_eq!(snap.outputs().count(), 1);
    let (line, headers, sent) = srv.join().unwrap();
    assert_eq!(line, "POST /v1beta/models/gemini-3.1-flash-image-preview:generateContent HTTP/1.1");
    assert!(headers.iter().any(|h| h.eq_ignore_ascii_case("authorization: Bearer sk-test-123")), "{headers:?}");
    let parts = sent.pointer("/contents/0/parts").and_then(Value::as_array).expect("parts");
    assert!(parts[0]["text"].as_str().unwrap().starts_with("Remove the text"), "{sent}");
    assert_eq!(parts[1]["inlineData"]["mimeType"], "image/png");
    assert_eq!(sent.pointer("/generationConfig/responseModalities"), Some(&json!(["TEXT", "IMAGE"])));
    assert_eq!(sent.pointer("/generationConfig/imageConfig/aspectRatio"), Some(&json!("3:2")), "the source's shape");
    assert!(sent.get("model").is_none(), "the model is in the address: {sent}");
    assert!(inner.submitted.lock().unwrap().is_empty(), "the shared adapter never saw it");
}

#[test]
fn a_gemini_fill_sends_the_mask_second_and_references_after_it() {
    let r = masked_fill("Remove the cup", None).with_input(InputRole::Reference, Payload::inline("image/png", png(16, 16)).unwrap());
    let v = gemini_body(&r).unwrap();
    let parts = v.pointer("/contents/0/parts").and_then(Value::as_array).unwrap();
    assert_eq!(parts.len(), 4, "instruction, source, mask, reference");
    let text = parts[0]["text"].as_str().unwrap();
    assert!(text.starts_with("Edit the first image. The second image is a mask"), "{text}");
    assert!(text.contains("The third image is a reference picture"), "{text}");
    assert_eq!(v.pointer("/generationConfig/imageConfig/aspectRatio"), Some(&json!("16:9")), "64x32 is nearest 16:9");
}

#[test]
fn the_gemini_address_sits_beside_the_relays_v1() {
    for base in ["https://relay.example/v1", "https://relay.example/v1/", " https://relay.example ", "https://relay.example/"] {
        assert_eq!(gemini_url(base, "gemini-3-pro-image-preview").unwrap(), "https://relay.example/v1beta/models/gemini-3-pro-image-preview:generateContent", "{base}");
    }
    assert_eq!(gemini_url("https://relay.example/api/v1", "m").unwrap(), "https://relay.example/api/v1beta/models/m:generateContent");
    for model in ["", "../x", "a/b", "m?key=1", "m:streamGenerateContent"] {
        assert!(gemini_url("https://relay.example/v1", model).is_err(), "{model}");
    }
}

#[test]
fn a_gemini_reply_gives_its_final_picture_or_says_why_there_is_none() {
    let out = gemini_pictures(&gemini_reply(&png(4, 4))).unwrap();
    assert!(matches!(&out[0].payload, Payload::Inline { media_type, .. } if media_type.as_str() == "image/png"));
    let snake = json!({"candidates": [{"content": {"parts": [{"inline_data": {"mime_type": "image/png", "data": base64_encode(&png(4, 4))}}]}}]});
    assert_eq!(gemini_pictures(&snake).unwrap().len(), 1);
    let thinking = json!({"candidates": [{"content": {"parts": [
        {"inlineData": {"mimeType": "image/png", "data": base64_encode(&png(2, 2))}, "thought": true},
        {"inlineData": {"mimeType": "image/png", "data": base64_encode(&png(4, 4))}},
    ]}}]});
    assert_eq!(gemini_pictures(&thinking).unwrap().len(), 1, "the draft made while thinking is not kept");
    let words = gemini_pictures(&json!({"candidates": [{"content": {"parts": [{"text": "I can't edit this picture."}]}, "finishReason": "STOP"}]})).unwrap_err();
    assert!(words.message.contains("I can't edit this picture"), "{}", words.message);
    let blocked = gemini_pictures(&json!({"promptFeedback": {"blockReason": "SAFETY"}})).unwrap_err();
    assert!(blocked.message.contains("SAFETY"), "{}", blocked.message);
    let stopped = gemini_pictures(&json!({"candidates": [{"finishReason": "IMAGE_SAFETY"}]})).unwrap_err();
    assert!(stopped.message.contains("IMAGE_SAFETY"), "{}", stopped.message);
    assert!(gemini_pictures(&json!({"candidates": [{"content": {"parts": [{"inlineData": {"data": "!!!"}}]}}]})).is_err());
}

#[test]
fn every_gemini_shape_is_one_the_models_make() {
    assert_eq!(nearest_ratio(1024, 1024), (1, 1));
    assert_eq!(nearest_ratio(1536, 1024), (3, 2));
    assert_eq!(nearest_ratio(1024, 1536), (2, 3));
    assert_eq!(nearest_ratio(100_000, 1), (21, 9));
    assert_eq!(nearest_ratio(1, 100_000), (9, 16));
    assert_eq!(nearest_ratio(0, 0), (1, 1));
}

#[test]
fn a_refused_gemini_fill_says_why_without_the_key() {
    let (base, srv) = server(400, json!({"error": {"code": 400, "message": "Unknown model for key sk-test-123", "status": "INVALID_ARGUMENT"}}));
    let (_, r) = relay(&base, Some("sk-test-123"));
    let job = r.submit(&ModelId::new("gemini-3-pro-image-preview").unwrap(), &fill("x", 64, 64)).unwrap();
    let JobState::Failed { error } = settled(&r, &job).state else { panic!("not failed") };
    assert_eq!(error.kind, ErrorKind::InvalidRequest);
    assert!(error.message.contains("Unknown model") && !error.message.contains("sk-test-123"), "{}", error.message);
    srv.join().unwrap();
}

/// A real `w`×`h` mask PNG as the shared layer gets it: white and transparent on the left half
/// (the fill), opaque black on the right.
fn mask_png(w: u32, h: u32) -> Vec<u8> {
    use photocraft_codecs::{self as codecs, ChannelLayout, Format, Image};
    let mut px = Vec::new();
    for _ in 0..h {
        for x in 0..w {
            px.extend_from_slice(if x < w / 2 { &[255, 255, 255, 0] } else { &[0, 0, 0, 255] });
        }
    }
    codecs::encode(&Image::from_u8(w, h, ChannelLayout::Rgba, px).unwrap(), Format::Png, &Default::default()).unwrap()
}

fn masked_fill(prompt: &str, edit_in_place: Option<bool>) -> Request {
    let mut r = Request::new(CapabilityId::parse("image.inpaint").unwrap())
        .with_input(InputRole::Source, Payload::inline("image/png", png(64, 32)).unwrap())
        .with_input(InputRole::Mask, Payload::inline("image/png", mask_png(64, 32)).unwrap())
        .with_input(InputRole::Prompt, Payload::text(prompt));
    if let Some(e) = edit_in_place {
        r = r.with_param(EDIT_IN_PLACE, json!(e));
    }
    r
}

/// craft-ai-integrations#200 for the relay: the mask goes as the second picture, opaque, and the
/// prompt is quoted inside the full instruction for the kind of fill.
#[test]
fn a_readable_mask_goes_second_as_black_and_white_with_the_full_instruction() {
    let v = body("doubao-seedream-4-0-250828", Route::Seedream, &masked_fill("Change the shirt to navy blue velvet.", Some(true))).unwrap();
    let images = v["image"].as_array().expect("source and mask");
    assert_eq!(images.len(), 2);
    let mask = images[1].as_str().unwrap().strip_prefix("data:image/png;base64,").unwrap();
    let mask = craft_ai_core::payload::base64_decode(mask).unwrap();
    let img = photocraft_codecs::decode(&mask).unwrap().convert(photocraft_codecs::ChannelLayout::Rgba, photocraft_codecs::SampleType::U8);
    let px = img.data();
    assert_eq!(&px[..4], &[255, 255, 255, 255], "the fill is opaque white");
    assert_eq!(&px[px.len() - 4..], &[0, 0, 0, 255], "the kept part opaque black");
    let prompt = v["prompt"].as_str().unwrap();
    assert!(prompt.starts_with("Edit the first image. The second image is a mask"), "{prompt}");
    assert!(prompt.contains("\"Change the shirt to navy blue velvet\""), "quoted, full stop dropped: {prompt}");
    assert!(prompt.contains("Everything the request does not name stays as it is now"), "edit in place: {prompt}");
    assert!(!prompt.contains(WHERE));
}

#[test]
fn a_fill_without_the_edit_flag_replaces_the_placeholder_and_references_come_third() {
    let r = masked_fill("Remove the cup", None).with_input(InputRole::Reference, Payload::inline("image/png", png(16, 16)).unwrap());
    let v = body("qwen-image-max", Route::Generations, &r).unwrap();
    assert_eq!(v["image"].as_array().map(Vec::len), Some(3), "source, mask, reference");
    let prompt = v["prompt"].as_str().unwrap();
    assert!(prompt.contains("placeholder and not part of the scene"), "{prompt}");
    assert!(prompt.contains("The third image is a reference picture"), "{prompt}");
    let flagged = body("qwen-image-max", Route::Generations, &masked_fill("Remove the cup", Some(false))).unwrap();
    assert!(flagged["prompt"].as_str().unwrap().contains("placeholder"));
}

#[test]
fn the_edit_flag_never_reaches_the_shared_adapter() {
    let r = masked_fill("Add a cup", Some(true)).with_param("quality", json!("high"));
    let shared = for_shared(&r);
    assert!(!shared.params.contains_key(EDIT_IN_PLACE));
    assert_eq!(shared.params.get("quality"), Some(&json!("high")));
    let plain = Request::new(CapabilityId::parse("image.inpaint").unwrap());
    assert!(matches!(for_shared(&plain), std::borrow::Cow::Borrowed(_)));
}
