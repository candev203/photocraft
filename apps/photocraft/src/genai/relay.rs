//! Generative Fill on an OpenAI-compatible relay's other picture models.
//!
//! The shared layer's OpenAI adapter sends a fill to `/images/edits` as a multipart upload with
//! a mask. A relay such as OpenLux serves that route for its GPT Image models only. Its other
//! picture models (ByteDance's Seedream, listed as `doubao-seedream-…`, Qwen Image, Grok Imagine,
//! FLUX Kontext, Wan and Kling Omni image) are served at `/images/generations` instead: a JSON
//! body that carries the picture as a `data:` URI, takes no mask, and answers with a link unless
//! `response_format` asks for the picture itself. Google's Gemini image models ("Nano Banana")
//! are not: a new-api relay takes only Imagen there and refuses them with "not supported model
//! for image generation". It serves them at Gemini's own `/v1beta/models/{model}:generateContent`
//! next to its `/v1`, with the pictures as `inlineData` parts and the picture back the same way.
//!
//! [`factory`] is the standard factory with the `openai` adapter wrapped by [`Relay`]: a fill
//! with one of those models takes its route, every other request goes to the shared adapter as
//! before, and a fill with a picture model the relay has no route for is refused before
//! anything is sent. Only Seedream has been seen to work this way; the others are offered as
//! untested. Neither route takes a mask field, so the selection's mask goes as the second picture
//! (white to change, black to keep) and the model is told what each picture is, with the full
//! instruction craft-ai-integrations#200 gives the mask-reading models: a removal fills a dimmed
//! placeholder, an edit in place changes only what the prompt names over the real picture.
//! PhotoCraft keeps only the selected part of what comes back.
//!
//! The key is sent only in the `Authorization` header, to the connection's own address, and is
//! removed from any message before it is shown.

use std::borrow::Cow;
use std::io::Read;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, PoisonError};
use std::time::Duration;

use craft_ai_client::ProviderFactory;
use craft_ai_core::payload::{base64_decode, base64_encode};
use craft_ai_core::secret::redact;
use craft_ai_core::{
    AiError, Connection, CostEstimate, ErrorKind, Event, InputRole, JobId, JobSnapshot, JobState, ModelId, ModelInfo, Output, Payload, Provider, Request,
    SecretString,
};
use serde_json::{Value, json};

/// The shared adapter this wraps.
const OPENAI: &str = "openai";
/// The request param (set by `genai.rs` for this adapter only) saying the fill is an edit in
/// place: the source shows the real picture under the selection. It never reaches the shared
/// adapter or the service.
pub(super) const EDIT_IN_PLACE: &str = "photocraftEditInPlace";
/// What the model is told, after the person's prompt, in place of a mask, when the mask can't be
/// sent as a picture (it could not be read).
pub(super) const WHERE: &str = "The soft, blurred, slightly darker patch in this picture marks the area to change. Change only that area, and keep everything else in the picture exactly as it is, with the same framing.";
/// Pixels asked for: 2048×2048 in area, which every Seedream 4 and 5 model accepts
/// (Seedream 5.0 asks for at least 2560×1440, 3,686,400).
const TARGET_PIXELS: f64 = 4_194_304.0;
const MIN_PIXELS: u64 = 3_686_400;
/// Widest and tallest shape the route takes.
const MAX_RATIO: f64 = 16.0;
/// The shapes every Gemini image model makes, as `aspectRatio` names them.
const GEMINI_RATIOS: [(u32, u32); 10] = [(1, 1), (2, 3), (3, 2), (3, 4), (4, 3), (4, 5), (5, 4), (9, 16), (16, 9), (21, 9)];
/// Longest reply read: a 2K picture in base64 is about 8 MB; anything past this is refused.
const MAX_REPLY: u64 = 64 * 1024 * 1024;
/// Longest error text shown, in characters.
const MAX_ERROR_CHARS: usize = 360;
/// Jobs remembered at once; the oldest finished ones are forgotten first.
const MAX_JOBS: usize = 32;
const CONNECT_TIMEOUT: Duration = Duration::from_secs(15);
/// Seedream takes 10 to 60 seconds for a 2K picture.
const REQUEST_TIMEOUT: Duration = Duration::from_secs(180);

/// How a relay's model takes a Generative Fill.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Route {
    /// `/images/edits` with a mask, through the shared adapter (GPT Image, DALL-E).
    Edits,
    /// `/images/generations` with the picture as JSON ([`Relay`]), with Seedream's size and
    /// watermark fields.
    Seedream,
    /// `/images/generations` with the picture as JSON ([`Relay`]), the other makers' picture
    /// models: no size is asked for, so the model keeps the picture's shape.
    Generations,
    /// Gemini's own `generateContent` beside the relay's `/v1` ([`Relay`]), Google's image
    /// models, which a relay doesn't take at `/images/generations`.
    Gemini,
    /// No route PhotoCraft knows for a fill.
    None,
}

/// The route a fill with `model` takes, by its maker. Models that only draw from words
/// (Seedream 3.0's `t2i`, Imagen) and video models get none.
pub(super) fn fill_route(model: &str) -> Route {
    use photocraft_engine::genai::ModelFamily as F;
    let id = model.to_ascii_lowercase();
    let has = |s: &str| id.contains(s);
    if has("t2i") || has("video") || has("i2v") {
        return Route::None;
    }
    match F::of(&id) {
        F::GptImage => Route::Edits,
        F::Seedream if has("seedream") => Route::Seedream,
        F::Gemini if (has("image") && !has("imagen")) || has("banana") => Route::Gemini,
        F::Qwen | F::Grok | F::Wan if has("image") => Route::Generations,
        F::Flux if has("kontext") => Route::Generations,
        F::Kling if has("omni-image") => Route::Generations,
        _ => Route::None,
    }
}

/// Whether a fill on `route` is sent by [`Relay`] itself (the [`Sender`]), not the shared adapter.
pub(super) fn sent_here(route: Route) -> bool {
    matches!(route, Route::Seedream | Route::Generations | Route::Gemini)
}

/// The standard factory, with the `openai` adapter wrapped by [`Relay`].
pub(super) fn factory() -> ProviderFactory {
    let standard = ProviderFactory::standard();
    let mut f = ProviderFactory::standard();
    f.register(OPENAI, move |c, key| {
        let inner = standard.build(c, key.clone())?;
        Ok(Arc::new(Relay::new(inner, c, key)))
    });
    f
}

/// Whether `request` asks for a picture to be changed (the requests a route is chosen for).
fn is_edit(request: &Request) -> bool {
    matches!(request.capability.as_str(), "image.inpaint" | "image.edit")
}

/// `request` without PhotoCraft's own [`EDIT_IN_PLACE`] param, as the shared adapter takes it.
fn for_shared(request: &Request) -> std::borrow::Cow<'_, Request> {
    if request.params.contains_key(EDIT_IN_PLACE) {
        let mut r = request.clone();
        r.params.remove(EDIT_IN_PLACE);
        std::borrow::Cow::Owned(r)
    } else {
        std::borrow::Cow::Borrowed(request)
    }
}

/// The shared OpenAI adapter, with fills on the relay's other picture models sent its way.
pub(super) struct Relay {
    inner: Arc<dyn Provider>,
    sender: Sender,
}

impl Relay {
    fn new(inner: Arc<dyn Provider>, connection: &Connection, key: Option<SecretString>) -> Relay {
        Relay { inner, sender: Sender::new(connection.endpoint.clone().unwrap_or_default(), key) }
    }
}

impl Provider for Relay {
    fn models(&self) -> Result<Vec<ModelInfo>, AiError> {
        self.inner.models()
    }

    fn estimate(&self, model: &ModelId, request: &Request) -> Result<Option<CostEstimate>, AiError> {
        if is_edit(request) && sent_here(fill_route(model.as_str())) { Ok(None) } else { self.inner.estimate(model, &for_shared(request)) }
    }

    fn submit(&self, model: &ModelId, request: &Request) -> Result<JobId, AiError> {
        if !is_edit(request) {
            return self.inner.submit(model, &for_shared(request));
        }
        match fill_route(model.as_str()) {
            Route::Edits => self.inner.submit(model, &for_shared(request)),
            route @ (Route::Seedream | Route::Generations | Route::Gemini) => self.sender.submit(model, route, request),
            Route::None => Err(AiError::unsupported(format!(
                "This service doesn't take a picture to change with {}. Choose a GPT Image, Seedream or other picture model, or connect the service again to refresh its list.",
                model.as_str()
            ))),
        }
    }

    fn poll(&self, job: &JobId) -> Result<JobSnapshot, AiError> {
        if self.sender.owns(job) { self.sender.poll(job) } else { self.inner.poll(job) }
    }

    fn cancel(&self, job: &JobId) -> Result<(), AiError> {
        if self.sender.owns(job) { self.sender.cancel(job) } else { self.inner.cancel(job) }
    }
}

/// A job: where to send what (and the route, which says how to read the reply), then what came
/// of it.
enum Job {
    Waiting { url: String, route: Route, body: Vec<u8> },
    /// Its call is out, on a thread of its own.
    Sending,
    /// Ended. `events` (the pictures) are handed over by the first poll after, once.
    Done { state: JobState, events: Vec<Event> },
}

impl Job {
    fn ended(state: JobState) -> Job {
        Job::Done { state, events: Vec::new() }
    }
}

/// The jobs, shared with the threads their calls are out on.
type Jobs = Arc<Mutex<Vec<(JobId, Job)>>>;

/// The relay's routes this module sends itself: `/images/generations`, and Gemini's
/// `generateContent`.
struct Sender {
    base: String,
    call: Caller,
    jobs: Jobs,
    next: AtomicU64,
}

/// What a call needs: the connection's agent and key, cloned onto the thread that sends it.
#[derive(Clone)]
struct Caller {
    key: Option<SecretString>,
    agent: ureq::Agent,
}

impl Sender {
    fn new(base: String, key: Option<SecretString>) -> Sender {
        let config = ureq::Agent::config_builder()
            .tls_config(craft_ai_http::tls_config())
            .proxy(craft_ai_http::proxy_for(&base))
            .http_status_as_error(false)
            .max_redirects(0)
            .max_redirects_will_error(false)
            .timeout_connect(Some(CONNECT_TIMEOUT))
            .timeout_global(Some(REQUEST_TIMEOUT))
            .user_agent("PhotoCraft")
            .build();
        Sender { base, call: Caller { key, agent: ureq::Agent::new_with_config(config) }, jobs: Arc::default(), next: AtomicU64::new(1) }
    }

    fn owns(&self, job: &JobId) -> bool {
        job.as_str().starts_with("relay-gen-") && self.jobs.lock().unwrap_or_else(PoisonError::into_inner).iter().any(|(id, _)| id == job)
    }

    /// Checks the request and keeps its body; it is sent on the first poll, once.
    fn submit(&self, model: &ModelId, route: Route, request: &Request) -> Result<JobId, AiError> {
        if self.base.trim().is_empty() {
            return Err(AiError::invalid("This connection has no address to send the picture to."));
        }
        let (url, body) = match route {
            Route::Gemini => (gemini_url(&self.base, model.as_str())?, gemini_body(request)?),
            _ => (format!("{}/images/generations", self.base.trim().trim_end_matches('/')), body(model.as_str(), route, request)?),
        };
        let body = serde_json::to_vec(&body).map_err(|e| AiError::new(ErrorKind::Internal, e.to_string()))?;
        let n = self.next.fetch_add(1, Ordering::Relaxed);
        let id = JobId::new(format!("relay-gen-{n}")).map_err(|e| AiError::new(ErrorKind::Internal, e.to_string()))?;
        let mut jobs = self.jobs.lock().unwrap_or_else(PoisonError::into_inner);
        while jobs.len() >= MAX_JOBS {
            match jobs.iter().position(|(_, j)| matches!(j, Job::Done { .. })) {
                Some(i) => {
                    jobs.remove(i);
                }
                None => return Err(AiError::new(ErrorKind::RateLimited, "Too many pictures are being made at once; wait for one to finish.")),
            }
        }
        jobs.push((id.clone(), Job::Waiting { url, route, body }));
        Ok(id)
    }

    /// Starts a waiting job's call on a thread of its own and reports it running; once the call
    /// is back, reports what came of it, its pictures once. Each call has its own thread, so the
    /// variations of a fill are out at the same time rather than one after another, and a poll
    /// never waits for the service (Cancel is seen at once). A failed call ends the job: it is
    /// never sent twice, so it is never billed twice.
    fn poll(&self, job: &JobId) -> Result<JobSnapshot, AiError> {
        let running = || JobSnapshot::new(JobState::Running { percent: None });
        let (url, route, body) = {
            let mut jobs = self.jobs.lock().unwrap_or_else(PoisonError::into_inner);
            let Some((_, j)) = jobs.iter_mut().find(|(id, _)| id == job) else {
                return Err(AiError::invalid("no such job"));
            };
            if let Job::Done { state, events } = j {
                return Ok(JobSnapshot { state: state.clone(), events: std::mem::take(events), usage: None });
            }
            match std::mem::replace(j, Job::Sending) {
                Job::Waiting { url, route, body } => (url, route, body),
                // Already out.
                other => {
                    *j = other;
                    return Ok(running());
                }
            }
        };
        let (jobs, call, id) = (Arc::clone(&self.jobs), self.call.clone(), job.clone());
        let started = std::thread::Builder::new().name("relay-fill".into()).spawn(move || {
            let (state, events) = match call.send(&url, route, &body) {
                Ok(outputs) => (JobState::Succeeded, outputs.into_iter().map(Event::Output).collect()),
                Err(error) => (JobState::Failed { error }, Vec::new()),
            };
            let mut jobs = jobs.lock().unwrap_or_else(PoisonError::into_inner);
            // A job cancelled (or forgotten) while its call was out stays that way.
            if let Some((_, j)) = jobs.iter_mut().find(|(i, _)| *i == id)
                && matches!(j, Job::Sending)
            {
                *j = Job::Done { state, events };
            }
        });
        if let Err(e) = started {
            let failed = JobState::Failed { error: AiError::new(ErrorKind::Internal, format!("could not start sending the picture: {e}")) };
            let mut jobs = self.jobs.lock().unwrap_or_else(PoisonError::into_inner);
            if let Some((_, j)) = jobs.iter_mut().find(|(id, _)| id == job) {
                *j = Job::ended(failed.clone());
            }
            return Ok(JobSnapshot::new(failed));
        }
        Ok(running())
    }

    fn cancel(&self, job: &JobId) -> Result<(), AiError> {
        let mut jobs = self.jobs.lock().unwrap_or_else(PoisonError::into_inner);
        if let Some((_, j)) = jobs.iter_mut().find(|(id, _)| id == job)
            && !matches!(j, Job::Done { state: JobState::Succeeded | JobState::Failed { .. }, .. })
        {
            *j = Job::ended(JobState::Cancelled);
        }
        Ok(())
    }
}

impl Caller {
    /// One call to `url`, and the pictures in its reply, read the way `route` answers.
    fn send(&self, url: &str, route: Route, body: &[u8]) -> Result<Vec<Output>, AiError> {
        let mut req = self.agent.post(url).content_type("application/json");
        if let Some(k) = &self.key {
            req = req.header("Authorization", format!("Bearer {}", k.expose()));
        }
        let resp = req.send(body).map_err(|e| self.scrub(AiError::new(ErrorKind::Network, format!("could not reach the server: {e}"))))?;
        let status = resp.status().as_u16();
        let retry_after = resp.headers().get("retry-after").and_then(|v| v.to_str().ok()).and_then(|s| s.trim().parse::<u64>().ok());
        let mut bytes = Vec::new();
        resp.into_body()
            .into_reader()
            .take(MAX_REPLY + 1)
            .read_to_end(&mut bytes)
            .map_err(|_| AiError::new(ErrorKind::Network, "the connection broke while reading the reply"))?;
        if u64::try_from(bytes.len()).unwrap_or(u64::MAX) > MAX_REPLY {
            return Err(AiError::new(ErrorKind::Provider, "the server's reply was too large"));
        }
        let reply: Option<Value> = serde_json::from_slice(&bytes).ok();
        if !(200..300).contains(&status) {
            let mut e = self.scrub(status_error(status, reply.as_ref()));
            e.retry_after_secs = retry_after.filter(|_| e.kind == ErrorKind::RateLimited);
            return Err(e);
        }
        let reply = reply.ok_or_else(|| AiError::new(ErrorKind::Provider, "the server returned a reply that is not JSON"))?;
        match route {
            Route::Gemini => gemini_pictures(&reply),
            _ => pictures(&reply),
        }
        .map_err(|e| self.scrub(e))
    }

    /// Removes the key from a message, then caps its length.
    fn scrub(&self, mut e: AiError) -> AiError {
        if let Some(k) = &self.key {
            e.message = redact(&e.message, &[k]);
        }
        if e.message.chars().count() > MAX_ERROR_CHARS {
            e.message = e.message.chars().take(MAX_ERROR_CHARS).collect();
        }
        e
    }
}

/// What a fill sends on a route [`Relay`] takes itself: what the model is told, and the pictures
/// in order (the source, the mask as a black-and-white picture, then any references) with their
/// media types, and the source's size when it can be read. A mask that can't be read is left out,
/// and the prompt then ends with [`WHERE`], as before masks were sent.
struct Parts<'a> {
    prompt: String,
    images: Vec<(&'static str, Cow<'a, [u8]>)>,
    size: Option<(u32, u32)>,
}

fn parts(request: &Request) -> Result<Parts<'_>, AiError> {
    let prompt = request
        .inputs
        .iter()
        .find_map(|i| match (&i.role, &i.payload) {
            (InputRole::Prompt, Payload::Text { text }) if !text.trim().is_empty() => Some(text.trim()),
            _ => None,
        })
        .ok_or_else(|| AiError::invalid("a fill needs a prompt"))?;
    let mut mask = request.inputs.iter().find_map(|i| match (&i.role, &i.payload) {
        (InputRole::Mask, Payload::Inline { data, .. }) => opaque_mask(data),
        _ => None,
    });
    let masked = mask.is_some();
    let references = request.inputs.iter().filter(|i| i.role == InputRole::Reference).count();
    let edit_in_place = request.params.get(EDIT_IN_PLACE).and_then(Value::as_bool).unwrap_or(false);
    let mut images = Vec::new();
    let mut size = None;
    for role in [InputRole::Source, InputRole::Mask, InputRole::Reference] {
        if role == InputRole::Mask {
            if let Some(m) = mask.take() {
                images.push(("image/png", Cow::Owned(m)));
            }
            continue;
        }
        for input in request.inputs.iter().filter(|i| i.role == role) {
            let Payload::Inline { media_type, data } = &input.payload else {
                return Err(AiError::invalid("the picture must be sent inline"));
            };
            let media = sniff(data).ok_or_else(|| AiError::invalid(format!("the picture is not a PNG, JPEG or WebP image ({})", media_type.as_str())))?;
            if role == InputRole::Source && size.is_none() {
                size = png_size(data);
            }
            images.push((media, Cow::Borrowed(data.as_slice())));
        }
    }
    if images.is_empty() {
        return Err(AiError::invalid("a fill needs a picture to change"));
    }
    let prompt = if masked { instruction(prompt, edit_in_place, references) } else { format!("{prompt}\n\n{WHERE}") };
    Ok(Parts { prompt, images, size })
}

/// The JSON sent for a fill to `/images/generations`: the [`parts`] with the pictures as `data:`
/// URIs, the picture itself back, and for Seedream also a size of the source's shape and no
/// watermark (the other makers' models keep the picture's shape without one).
pub(super) fn body(model: &str, route: Route, request: &Request) -> Result<Value, AiError> {
    let Parts { prompt, images, size } = parts(request)?;
    let mut images: Vec<Value> = images.iter().map(|(media, data)| Value::String(format!("data:{media};base64,{}", base64_encode(data)))).collect();
    let image = if images.len() == 1 { images.remove(0) } else { Value::Array(images) };
    let mut v = json!({
        "model": model,
        "prompt": prompt,
        "image": image,
        "response_format": "b64_json",
    });
    if route == Route::Seedream
        && let Some(o) = v.as_object_mut()
    {
        let (w, h) = request_size(size.unwrap_or((1, 1)));
        o.insert("size".into(), Value::String(format!("{w}x{h}")));
        o.insert("watermark".into(), Value::Bool(false));
    }
    Ok(v)
}

/// Gemini's `generateContent` for `model` beside the relay's address: `https://relay/v1` gives
/// `https://relay/v1beta/models/{model}:generateContent`. A model name that would change the path
/// is refused.
pub(super) fn gemini_url(base: &str, model: &str) -> Result<String, AiError> {
    if model.is_empty() || !model.chars().all(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.')) {
        return Err(AiError::invalid(format!("{model} is not a model name this route can send")));
    }
    let base = base.trim().trim_end_matches('/');
    let root = base.strip_suffix("/v1").unwrap_or(base);
    Ok(format!("{root}/v1beta/models/{model}:generateContent"))
}

/// The JSON sent for a fill to Gemini's `generateContent`: the instruction, then the [`parts`]'
/// pictures inline, a picture asked back, in the supported shape nearest the source's.
pub(super) fn gemini_body(request: &Request) -> Result<Value, AiError> {
    let Parts { prompt, images, size } = parts(request)?;
    let mut content = vec![json!({"text": prompt})];
    content.extend(images.iter().map(|(media, data)| json!({"inlineData": {"mimeType": media, "data": base64_encode(data)}})));
    let mut config = json!({"responseModalities": ["TEXT", "IMAGE"]});
    if let (Some((w, h)), Some(o)) = (size, config.as_object_mut()) {
        let (a, b) = nearest_ratio(w, h);
        o.insert("imageConfig".into(), json!({"aspectRatio": format!("{a}:{b}")}));
    }
    Ok(json!({
        "contents": [{"role": "user", "parts": content}],
        "generationConfig": config,
    }))
}

/// The shape in [`GEMINI_RATIOS`] closest to `w`:`h`, compared on a log scale (2:1 and 1:2 are as
/// far from 1:1 as each other).
pub(super) fn nearest_ratio(w: u32, h: u32) -> (u32, u32) {
    if w == 0 || h == 0 {
        return (1, 1);
    }
    let want = (f64::from(w) / f64::from(h)).ln();
    let off = |r: &(u32, u32)| ((f64::from(r.0) / f64::from(r.1)).ln() - want).abs();
    GEMINI_RATIOS.iter().copied().min_by(|a, b| off(a).total_cmp(&off(b))).unwrap_or((1, 1))
}

/// The mask PNG the shared layer is given (white and transparent where the fill goes, opaque
/// black where the picture is kept) as an opaque black-and-white PNG: a model reading it as a
/// picture would otherwise see its transparent part as whatever it lays transparency over.
/// `None` if it can't be read.
pub(super) fn opaque_mask(png: &[u8]) -> Option<Vec<u8>> {
    use photocraft_codecs::{self as codecs, ChannelLayout, Format, Image, SampleType};
    let opts = codecs::DecodeOptions {
        limits: codecs::Limits { max_width: 8192, max_height: 8192, max_pixels: 40_000_000, max_alloc: 256 * 1024 * 1024 },
        keep_orientation: false,
    };
    let img = codecs::decode_as_with(Format::Png, png, &opts).ok()?.convert(ChannelLayout::Rgba, SampleType::U8);
    let (w, h) = (img.width(), img.height());
    if w == 0 || h == 0 {
        return None;
    }
    let mut px = img.data().to_vec();
    for p in px.as_chunks_mut::<4>().0 {
        // The coverage is in the colour channels (white = fill); keep it, drop the transparency.
        let g = p[0];
        *p = [g, g, g, 255];
    }
    let out = Image::from_u8(w, h, ChannelLayout::Rgba, px).ok()?;
    codecs::encode(&out, Format::Png, &Default::default()).ok()
}

/// What the model is told when the mask goes as the second picture (references from the third
/// on): the instruction craft-ai-integrations#200 gives the models that read a mask picture, with
/// `prompt` (PhotoCraft's written-out task instruction, or the person's own words) quoted as the
/// change asked for. `edit_in_place`: the white area shows the real picture and only what the
/// prompt names changes; otherwise it shows a dimmed, blurred placeholder to replace whole.
pub(super) fn instruction(prompt: &str, edit_in_place: bool, references: usize) -> String {
    let request = prompt.split_whitespace().collect::<Vec<_>>().join(" ");
    let request = request.trim_end_matches('.').trim_end();
    let base = if edit_in_place {
        format!(
            "Edit the first image. The second image is a mask the same size: white marks the only \
             area you may change, black the area that must stay exactly as it is. The requested \
             change is: \"{request}\". Before editing, study the whole first image: what the scene \
             and its subject are, where the light comes from, the perspective and depth. Make only \
             the requested change, and only inside the white area. Everything the request does not \
             name stays as it is now, inside the white area too: the same subject, identity, face, \
             expression, pose, hair, skin, clothing, objects, colours and background. If the request \
             names a part of the subject (an eye, a sleeve, a sign), change that part alone and keep \
             its place, size and angle. If it adds something, give it the right size for its place \
             in the perspective, light it from the same direction, and give it shadows and \
             reflections that match. The changed pixels must blend into the picture around them with \
             no visible seam or edge, with the same focus, noise, grain and colour balance. Keep \
             everything in the black area, the framing, the scale and the position of every object \
             exactly as they are. Reply with the edited image only."
        )
    } else {
        format!(
            "Edit the first image. The second image is a mask the same size: white marks the area of \
             the first image to fill, black the area to keep. Whatever the white area shows now is a \
             dimmed, blurred placeholder and not part of the scene: replace all of it. The requested \
             change is: \"{request}\". Before editing, study the whole first image: what the scene \
             is, where the light comes from, the perspective and depth, and what runs up to the \
             placeholder. Fill it with sharp, detailed content that has the same focus, noise and \
             grain as its surroundings, and carry on anything that crosses its edge (lines, edges, \
             horizon, patterns, objects partly outside it) the way it would plausibly continue. Add \
             nothing the request and the picture around it don't call for. Keep everything in the \
             black area, the framing, the scale and the position of every object exactly as they \
             are. Reply with the edited image only."
        )
    };
    let (which, them) = match references {
        0 => return base,
        1 => ("The third image is a reference picture".to_owned(), "it"),
        n => (format!("Images 3 to {} are reference pictures", n + 2), "them"),
    };
    format!(
        "{base} {which} from the person: use {them} only as a guide to what the new content in the \
         white area should look like, such as its subject, style, colours or materials. Do not paste \
         {them} in whole, and do not change the black area to match {them}."
    )
}

/// A size of the source's shape, about [`TARGET_PIXELS`] in area and never under [`MIN_PIXELS`],
/// in multiples of 8, its shape held within 1:16 and 16:1.
pub(super) fn request_size((w, h): (u32, u32)) -> (u32, u32) {
    let ratio = (f64::from(w.max(1)) / f64::from(h.max(1))).clamp(1.0 / MAX_RATIO, MAX_RATIO);
    let side = |v: f64| ((v / 8.0).round().max(1.0) * 8.0) as u32;
    let (mut rw, mut rh) = (side((TARGET_PIXELS * ratio).sqrt()), side((TARGET_PIXELS / ratio).sqrt()));
    while u64::from(rw) * u64::from(rh) < MIN_PIXELS {
        if rw >= rh { rw += 8 } else { rh += 8 }
    }
    (rw, rh)
}

/// A PNG's width and height, from its header.
fn png_size(data: &[u8]) -> Option<(u32, u32)> {
    if data.get(..8)? != b"\x89PNG\r\n\x1a\n" || data.get(12..16)? != b"IHDR" {
        return None;
    }
    let w = u32::from_be_bytes(data.get(16..20)?.try_into().ok()?);
    let h = u32::from_be_bytes(data.get(20..24)?.try_into().ok()?);
    (w > 0 && h > 0).then_some((w, h))
}

/// The media type the bytes are, if they are a PNG, JPEG or WebP picture.
fn sniff(data: &[u8]) -> Option<&'static str> {
    if data.starts_with(b"\x89PNG\r\n\x1a\n") {
        Some("image/png")
    } else if data.starts_with(&[0xff, 0xd8, 0xff]) {
        Some("image/jpeg")
    } else if data.get(..4) == Some(b"RIFF") && data.get(8..12) == Some(b"WEBP") {
        Some("image/webp")
    } else {
        None
    }
}

/// The pictures in a successful reply. A reply with links only is refused: one was not asked for.
pub(super) fn pictures(reply: &Value) -> Result<Vec<Output>, AiError> {
    let data = reply.get("data").and_then(Value::as_array).filter(|d| !d.is_empty()).ok_or_else(|| {
        AiError::new(
            ErrorKind::Provider,
            match upstream_message(reply) {
                Some(m) => format!("the service returned no picture: {m}"),
                None => "the service returned no picture".to_owned(),
            },
        )
    })?;
    let mut outputs = Vec::new();
    for item in data {
        let Some(b64) = item.get("b64_json").and_then(Value::as_str) else {
            continue;
        };
        let b64 = b64.split_once("base64,").map_or(b64, |(_, rest)| rest);
        let bytes = base64_decode(b64.trim()).ok_or_else(|| AiError::new(ErrorKind::Provider, "a returned picture was not valid base64"))?;
        let media = sniff(&bytes).ok_or_else(|| AiError::new(ErrorKind::Provider, "a returned picture is not a PNG, JPEG or WebP image"))?;
        outputs.push(Output { payload: Payload::inline(media, bytes)?, label: None });
    }
    if outputs.is_empty() {
        return Err(AiError::new(ErrorKind::Provider, "the service returned a link instead of the picture"));
    }
    Ok(outputs)
}

/// The pictures in a successful `generateContent` reply: the `inlineData` parts of its
/// candidates, past the model's thoughts (Gemini 3 drafts pictures while it thinks). A reply
/// without one says why, with what the model wrote instead or why it stopped.
pub(super) fn gemini_pictures(reply: &Value) -> Result<Vec<Output>, AiError> {
    let parts: Vec<&Value> = reply
        .get("candidates")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .filter_map(|c| c.pointer("/content/parts").and_then(Value::as_array))
        .flatten()
        .filter(|p| !p.get("thought").and_then(Value::as_bool).unwrap_or(false))
        .collect();
    let mut outputs = Vec::new();
    for part in &parts {
        let Some(b64) = part.get("inlineData").or_else(|| part.get("inline_data")).and_then(|d| d.get("data")).and_then(Value::as_str) else {
            continue;
        };
        let bytes = base64_decode(b64.trim()).ok_or_else(|| AiError::new(ErrorKind::Provider, "a returned picture was not valid base64"))?;
        let media = sniff(&bytes).ok_or_else(|| AiError::new(ErrorKind::Provider, "a returned picture is not a PNG, JPEG or WebP image"))?;
        outputs.push(Output { payload: Payload::inline(media, bytes)?, label: None });
    }
    if !outputs.is_empty() {
        return Ok(outputs);
    }
    let said = parts.iter().filter_map(|p| p.get("text").and_then(Value::as_str)).map(str::trim).filter(|t| !t.is_empty()).collect::<Vec<_>>().join(" ");
    let why = upstream_message(reply)
        .or_else(|| (!said.is_empty()).then_some(said))
        .or_else(|| reply.pointer("/promptFeedback/blockReason").and_then(Value::as_str).map(|r| format!("the request was blocked ({r})")))
        .or_else(|| reply.pointer("/candidates/0/finishReason").and_then(Value::as_str).map(|r| format!("the model stopped ({r})")));
    Err(AiError::new(
        ErrorKind::Provider,
        match why {
            Some(m) => format!("the service returned no picture: {m}"),
            None => "the service returned no picture".to_owned(),
        },
    ))
}

/// The service's own words about a failure, if its reply has any.
fn upstream_message(reply: &Value) -> Option<String> {
    let e = reply.get("error")?;
    let text = e.get("message").and_then(Value::as_str).or_else(|| e.as_str())?.trim();
    (!text.is_empty()).then(|| text.to_owned())
}

/// A failed call's kind, from its status, with the service's words when it gave any.
pub(super) fn status_error(status: u16, reply: Option<&Value>) -> AiError {
    let words = reply.and_then(upstream_message);
    let lower = words.as_deref().unwrap_or_default().to_ascii_lowercase();
    let out_of_credit = ["quota", "insufficient", "balance", "credit", "余额", "额度"].iter().any(|w| lower.contains(w));
    let kind = match status {
        401 | 403 => ErrorKind::Auth,
        402 => ErrorKind::Quota,
        429 if out_of_credit => ErrorKind::Quota,
        429 => ErrorKind::RateLimited,
        400 | 404 | 405 | 413 | 415 | 422 => ErrorKind::InvalidRequest,
        _ => ErrorKind::Provider,
    };
    let message = match words {
        Some(w) => format!("the service refused the request ({status}): {w}"),
        None => format!("the service refused the request ({status})"),
    };
    AiError::new(kind, message)
}

#[cfg(test)]
mod tests;
