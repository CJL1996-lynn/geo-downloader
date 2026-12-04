//! Right-side download conversation.
//!
//! A local OpenAI-compatible model may interpret free text. Sheet numbers,
//! estimates and task creation do not depend on it. Downloads are created only
//! after the sheet list and estimate are on screen and the user confirms.

use std::sync::Arc;
use std::time::Duration;

use dashmap::DashMap;
use serde::Serialize;
use serde_json::{json, Value};
use tauri::{AppHandle, State};

use crate::admin::{self, ResolvedAdmin};
use crate::commands::{self, DownloadRequest, PolygonCoord};
use crate::map_sheet::{self, SheetClip, SheetJob};
use crate::settings::{AppSettings, EmptyTileProbeAction, SettingsManager};
use crate::task::{BatchOptions, TaskManager};
use crate::tile::Bounds;

const KEYRING_SERVICE: &str = "GeoD";
const KEYRING_ACCOUNT: &str = "download-agent-api-key";
const BATCH_LIMIT: usize = 2;
const ESTIMATE_NOTE: &str =
    "瓦片数和体积来自现有估算，按图源典型瓦片大小粗算，不是精确磁盘占用。这里不估计耗时。";
const LOGIN_NOTE: &str = "这次走桌面端下载任务，不经过 CLI，也不使用托管 MCP（托管 MCP 不能下载 Google）。桌面端任何级别都不需要 GeoD 登录；如果改走 CLI 或 MCP，zoom ≥ 6 才需要登录。";
const LEGAL_NOTE: &str = "第三方影像版权归图源提供方。GeoD 不内置这些瓦片，也不授予下载或再分发许可。请自行遵守服务条款和法律法规。";
const DATAV_NOTE: &str = "边界来自阿里云 DataV（areas_v3），坐标已从 GCJ-02 转为 WGS84。这是展示用行政区划，不是官方测绘界线。";
const SUGGESTED_ZOOM_NOTE: &str = "1:1 万是 GB/T 13989 的分幅比例尺，不能换算成瓦片级别，软件里也没有这张对照表。z17 或 z18 只是大约 1 米地面分辨率的经验建议，不是规范。";

#[derive(Default)]
pub struct DownloadAgentRuntime {
    sessions: DashMap<String, Session>,
}

#[derive(Clone, Debug, Default)]
struct Session {
    slots: Slots,
    boundary: Option<Boundary>,
    jobs: Vec<SheetJob>,
    estimate: Option<EstimateSummary>,
    estimate_fp: Option<String>,
    phase: Phase,
    notices: Vec<String>,
    announced_boundary: bool,
    started_ids: Vec<String>,
}

#[derive(Clone, Debug, Default)]
struct Slots {
    place: Option<String>,
    source: Option<String>,
    extent: Option<ExtentMode>,
    clip: Option<ClipMode>,
    zooms: Option<Vec<u8>>,
    save_dir: Option<String>,
    format: Option<String>,
    compression: Option<String>,
    build_pyramid: Option<bool>,
    overlays: Option<Vec<String>>,
    concurrency: Option<usize>,
    proxy: Option<ProxyChoice>,
    options_accepted: bool,
}

#[derive(Clone, Debug)]
struct Boundary {
    adcode: String,
    name: String,
    polygons: Vec<Vec<Vec<[f64; 2]>>>,
}

#[derive(Clone, Debug)]
struct EstimateSummary {
    tile_count: u64,
    tile_download_mb: f64,
    estimated_output_mb: f64,
    warnings: Vec<String>,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
enum Phase {
    #[default]
    Collecting,
    AwaitingConfirm,
    Started,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum ExtentMode {
    Sheets,
    Single,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum ClipMode {
    FullFrame,
    Intersection,
}

#[derive(Clone, Debug, PartialEq, Eq)]
enum ProxyChoice {
    Off,
    Url(String),
}

struct Step {
    reply: String,
    effect: Effect,
}

enum Effect {
    None,
    Resolve(String),
    Prepare,
    Start(Vec<PlannedTask>),
}

struct PlannedTask {
    task_name: String,
    source_name: String,
    request: DownloadRequest,
}

#[derive(Clone, Debug, Default)]
struct LlmDelta {
    place: Option<String>,
    source: Option<String>,
    extent: Option<ExtentMode>,
    save_dir: Option<String>,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub struct AgentReply {
    pub reply: String,
    pub phase: String,
    pub plan: Option<PlanCard>,
    pub model_note: Option<String>,
    pub started_task_ids: Vec<String>,
}

#[derive(Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct PlanCard {
    pub place_name: String,
    pub adcode: String,
    pub boundary_note: String,
    pub source_id: String,
    pub source_name: String,
    pub layout: String,
    pub clip: String,
    pub zooms: Vec<u8>,
    pub format: String,
    pub compression: String,
    pub build_pyramid: bool,
    pub pyramid_note: String,
    pub overlays: Vec<String>,
    pub concurrency: usize,
    pub batch_limit: usize,
    pub naming_example: String,
    pub save_dir: String,
    pub proxy_label: String,
    pub missing_tile_label: String,
    pub login_note: String,
    pub legal_note: String,
    pub sheet_count: usize,
    pub sheet_numbers: Vec<String>,
    pub tile_count: u64,
    pub tile_download_mb: f64,
    pub estimated_output_mb: f64,
    pub estimate_note: String,
    pub warnings: Vec<String>,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub struct AgentStatus {
    pub base_url: String,
    pub model: String,
    pub api_key_configured: bool,
}

#[tauri::command]
pub async fn download_agent_chat(
    runtime: State<'_, DownloadAgentRuntime>,
    app: AppHandle,
    task_manager: State<'_, Arc<TaskManager>>,
    session_id: String,
    message: String,
) -> Result<AgentReply, String> {
    turn(runtime, app, task_manager, session_id, Turn::Text(message)).await
}

#[tauri::command]
pub async fn download_agent_confirm(
    runtime: State<'_, DownloadAgentRuntime>,
    app: AppHandle,
    task_manager: State<'_, Arc<TaskManager>>,
    session_id: String,
) -> Result<AgentReply, String> {
    turn(runtime, app, task_manager, session_id, Turn::Confirm).await
}

#[tauri::command]
pub async fn download_agent_reset(
    runtime: State<'_, DownloadAgentRuntime>,
    session_id: String,
) -> Result<(), String> {
    runtime.sessions.remove(&session_id);
    Ok(())
}

#[tauri::command]
pub async fn download_agent_export_sheets(
    runtime: State<'_, DownloadAgentRuntime>,
    session_id: String,
    path: String,
) -> Result<String, String> {
    let session = runtime
        .sessions
        .get(&session_id)
        .ok_or("还没有可导出的图幅，请先生成清单")?
        .clone();
    if session.jobs.is_empty() {
        return Err("还没有可导出的图幅，请先生成清单".into());
    }
    let payload = if path.to_ascii_lowercase().ends_with(".csv") {
        sheets_csv(&session)
    } else {
        serde_json::to_string_pretty(&sheets_geojson(&session)).map_err(|err| err.to_string())?
    };
    if let Some(parent) = std::path::Path::new(&path).parent() {
        if !parent.as_os_str().is_empty() {
            std::fs::create_dir_all(parent).map_err(|err| format!("无法创建目录: {err}"))?;
        }
    }
    std::fs::write(&path, payload).map_err(|err| format!("无法写入图幅清单: {err}"))?;
    Ok(path)
}

#[tauri::command]
pub async fn download_agent_status() -> Result<AgentStatus, String> {
    let settings = SettingsManager::new()?.get()?;
    let api_key_configured = tokio::task::spawn_blocking(stored_api_key)
        .await
        .map_err(|err| format!("读取凭据失败: {err}"))?
        .ok()
        .flatten()
        .is_some();
    Ok(AgentStatus {
        base_url: settings.download_agent_base_url,
        model: settings.download_agent_model,
        api_key_configured,
    })
}

#[tauri::command]
pub async fn download_agent_probe() -> Result<String, String> {
    let settings = SettingsManager::new()?.get()?;
    let key = tokio::task::spawn_blocking(stored_api_key)
        .await
        .map_err(|err| err.to_string())?
        .ok()
        .flatten();
    let url = models_url(&settings.download_agent_base_url);
    let client = reqwest::Client::builder()
        .connect_timeout(Duration::from_secs(2))
        .timeout(Duration::from_secs(8))
        .build()
        .map_err(|err| err.to_string())?;
    let mut request = client.get(&url);
    if let Some(key) = key.as_deref() {
        request = request.bearer_auth(key);
    }
    let response = request
        .send()
        .await
        .map_err(|err| format!("连不上 {}: {err}", settings.download_agent_base_url))?;
    if !response.status().is_success() {
        return Err(format!("模型接口返回 HTTP {}", response.status()));
    }
    Ok(format!(
        "已连通 {}，模型名「{}」。",
        settings.download_agent_base_url, settings.download_agent_model
    ))
}

#[tauri::command]
pub async fn download_agent_set_api_key(api_key: String) -> Result<(), String> {
    let api_key = api_key.trim().to_string();
    if api_key.is_empty() {
        return Err("API Key 为空。本地 Ollama 通常不需要 Key。".into());
    }
    tokio::task::spawn_blocking(move || set_api_key(&api_key))
        .await
        .map_err(|err| err.to_string())?
}

#[tauri::command]
pub async fn download_agent_delete_api_key() -> Result<(), String> {
    tokio::task::spawn_blocking(delete_api_key)
        .await
        .map_err(|err| err.to_string())?
}

enum Turn {
    Text(String),
    Confirm,
}

async fn turn(
    runtime: State<'_, DownloadAgentRuntime>,
    app: AppHandle,
    task_manager: State<'_, Arc<TaskManager>>,
    session_id: String,
    event: Turn,
) -> Result<AgentReply, String> {
    let settings = SettingsManager::new()?.get()?;
    let mut session = runtime
        .sessions
        .get(&session_id)
        .map(|item| item.clone())
        .unwrap_or_default();
    let (llm, model_note) = match &event {
        Turn::Text(text) if should_ask_model(text) => interpret_with_model(&settings, text).await,
        _ => (None, None),
    };
    let mut step = match event {
        Turn::Text(text) => on_user_text(&mut session, &text, &settings, llm),
        Turn::Confirm => on_confirm_button(&mut session),
    };
    for _ in 0..4 {
        match step.effect {
            Effect::Resolve(query) => {
                match admin::resolve_admin_place(&query).await {
                    Ok(resolved) => apply_boundary(&mut session, resolved)?,
                    Err(err) => {
                        session.slots.place = None;
                        step = Step {
                            reply: format!("没能定位「{query}」的行政区边界：{err}"),
                            effect: Effect::None,
                        };
                        break;
                    }
                }
                step = reconcile(&mut session, &settings);
            }
            Effect::Prepare => {
                step = finish_prepare(&mut session, &settings)?;
            }
            Effect::Start(tasks) => {
                step = create_tasks(&app, &task_manager, &mut session, tasks).await;
                break;
            }
            Effect::None => break,
        }
    }
    let reply = AgentReply {
        reply: step.reply,
        phase: phase_name(session.phase).into(),
        plan: plan_card(&session, &settings),
        model_note,
        started_task_ids: session.started_ids.clone(),
    };
    runtime.sessions.insert(session_id, session);
    Ok(reply)
}

fn apply_boundary(session: &mut Session, resolved: ResolvedAdmin) -> Result<(), String> {
    let polygons = map_sheet::polygons_from_geojson(&resolved.geojson)?;
    session.boundary = Some(Boundary {
        adcode: resolved.adcode,
        name: resolved.name,
        polygons,
    });
    session.announced_boundary = false;
    session.invalidate_plan();
    Ok(())
}

async fn create_tasks(
    app: &AppHandle,
    task_manager: &Arc<TaskManager>,
    session: &mut Session,
    tasks: Vec<PlannedTask>,
) -> Step {
    let batch = BatchOptions {
        id: uuid::Uuid::new_v4().to_string(),
        limit: BATCH_LIMIT,
    };
    let total = tasks.len();
    for (index, mut task) in tasks.into_iter().enumerate() {
        if let Some(path) = task.request.save_path.as_deref() {
            task.request.save_path = Some(unique_path(path));
        }
        match commands::create_download_task_inner(
            app.clone(),
            task_manager,
            task.request,
            task.task_name,
            task.source_name,
            Some(batch.clone()),
        )
        .await
        {
            Ok(created) => session.started_ids.push(created.task_id),
            Err(err) => {
                session.phase = if session.started_ids.is_empty() {
                    Phase::AwaitingConfirm
                } else {
                    Phase::Started
                };
                return Step {
                    reply: format!(
                        "已创建 {} 个任务，第 {} 个失败：{err}。已经创建的任务可以在下载中心取消。",
                        session.started_ids.len(),
                        index + 1
                    ),
                    effect: Effect::None,
                };
            }
        }
    }
    session.phase = Phase::Started;
    Step {
        reply: format!(
            "已创建 {total} 个下载任务。图幅之间最多同时进行 {BATCH_LIMIT} 个，可以在下载中心查看进度。确认之前没有开始拉取瓦片。"
        ),
        effect: Effect::None,
    }
}

fn on_user_text(
    session: &mut Session,
    text: &str,
    settings: &AppSettings,
    llm: Option<LlmDelta>,
) -> Step {
    let phase_before = session.phase;
    let before = session.fingerprint();
    apply_text(session, text, settings, llm);
    let changed = session.fingerprint() != before;
    if !changed
        && is_explicit_confirm(text)
        && phase_before == Phase::AwaitingConfirm
        && session.estimate_matches()
    {
        return start_step(session, settings);
    }
    if !changed && is_explicit_confirm(text) && phase_before == Phase::Started {
        return Step {
            reply: "这些任务已经创建，可以在下载中心查看。要再下一组，直接改条件，或点「新对话」。"
                .into(),
            effect: Effect::None,
        };
    }
    reconcile(session, settings)
}

fn on_confirm_button(session: &mut Session) -> Step {
    if session.phase == Phase::AwaitingConfirm && session.estimate_matches() {
        return Step {
            reply: "确认已收到，正在创建下载任务。".into(),
            effect: Effect::Start(match planned_tasks(session) {
                Ok(tasks) => tasks,
                Err(err) => {
                    return Step {
                        reply: err,
                        effect: Effect::None,
                    };
                }
            }),
        };
    }
    Step {
        reply: "还不能开始下载。需要先补齐条件，生成图幅清单和估算，再明确确认。".into(),
        effect: Effect::None,
    }
}

fn start_step(session: &Session, _settings: &AppSettings) -> Step {
    match planned_tasks(session) {
        Ok(tasks) => Step {
            reply: "确认已收到，正在创建下载任务。".into(),
            effect: Effect::Start(tasks),
        },
        Err(err) => Step {
            reply: err,
            effect: Effect::None,
        },
    }
}

fn reconcile(session: &mut Session, settings: &AppSettings) -> Step {
    if session.boundary.is_none() {
        if let Some(place) = session.slots.place.clone() {
            return with_notices(
                session,
                "正在查找行政区边界。".into(),
                Effect::Resolve(place),
            );
        }
        return with_notices(
            session,
            "要下载哪里的影像？例如「重庆市北碚区」，也可以直接给 6 位 adcode。".into(),
            Effect::None,
        );
    }
    let boundary_line = boundary_announcement(session);
    if session.slots.source.is_none() {
        return with_notices(session, format!("{boundary_line}用哪个图源？说「谷歌」会用内置 Google 卫星 google_satellite（最大 20 级，这些瓦片地址不需要 Google API Key）。也可以指定谷歌地图或谷歌混合。"), Effect::None);
    }
    if session.slots.extent.is_none() {
        return with_notices(session, "范围怎么定？要按行政区生成 GB/T 13989 的 1:1 万标准分幅并逐幅下载，可以说「按行政边界生成 1:1 万格网，按格网下载」。1:1 万不能当成缩放级别。也可以说「整个行政区合成一张图」。".into(), Effect::None);
    }
    if session.slots.extent == Some(ExtentMode::Sheets) && session.slots.clip.is_none() {
        return with_notices(session, format!("每个 1:1 万图幅怎么取？\n1. 完整标准图框，包含行政区外面的部分\n2. 只保留与行政区相交的部分，按边界做透明裁剪\n\n{SUGGESTED_ZOOM_NOTE}\n请同时告诉我级别，例如：完整标准图框，17级。"), Effect::None);
    }
    if session.slots.zooms.is_none() {
        return with_notices(session, format!("{SUGGESTED_ZOOM_NOTE}\n请直接指定级别，例如「17级」。说「用默认级别」则会采用设置里的默认级别，那仍然不是比例尺换算。"), Effect::None);
    }
    if session.slots.save_dir.is_none() {
        return with_notices(
            session,
            "文件保存到哪个文件夹？输入完整路径，或点输入栏旁的文件夹按钮。".into(),
            Effect::None,
        );
    }
    if !session.slots.options_accepted {
        return with_notices(session, options_prompt(session, settings), Effect::None);
    }
    if !session.estimate_matches() {
        return Step {
            reply: "条件已齐，正在生成图幅清单并估算。还没有开始下载。".into(),
            effect: Effect::Prepare,
        };
    }
    with_notices(
        session,
        "图幅和估算已经给出。回复「确认下载」或点确认后才会创建任务。改级别或裁剪方式会重新估算。"
            .into(),
        Effect::None,
    )
}

fn finish_prepare(session: &mut Session, settings: &AppSettings) -> Result<Step, String> {
    let jobs = build_jobs(session)?;
    let estimate = estimate_jobs(session, &jobs, settings)?;
    session.jobs = jobs;
    session.estimate = Some(estimate);
    session.estimate_fp = Some(session.fingerprint());
    session.phase = Phase::AwaitingConfirm;
    let card = plan_card(session, settings).ok_or("估算结果不完整")?;
    Ok(Step {
        reply: render_plan(&card),
        effect: Effect::None,
    })
}

fn apply_text(session: &mut Session, text: &str, settings: &AppSettings, llm: Option<LlmDelta>) {
    if let Some(place) =
        place_query_from_text(text).or_else(|| llm.as_ref().and_then(|item| item.place.clone()))
    {
        let current = session.slots.place.clone();
        let same = current
            .as_deref()
            .is_some_and(|item| item == place || item.contains(&place) || place.contains(item));
        if !same {
            session.slots.place = Some(place);
            session.boundary = None;
            session.announced_boundary = false;
            session.invalidate_plan();
        }
    }
    if session.slots.source.is_none() {
        if let Some(source) =
            extract_source(text).or_else(|| llm.as_ref().and_then(|item| item.source.clone()))
        {
            session.slots.source = Some(source);
        }
    } else if let Some(source) = extract_source(text) {
        if session.slots.source.as_deref() != Some(source.as_str()) {
            session.slots.source = Some(source);
            session.invalidate_plan();
        }
    }
    let extent = extract_extent(text)
        .or_else(|| llm.as_ref().and_then(|item| item.extent))
        .or_else(|| implied_single_extent(text).then_some(ExtentMode::Single));
    if let Some(extent) = extent {
        if session.slots.extent != Some(extent) {
            session.slots.extent = Some(extent);
            if extent == ExtentMode::Single {
                session.slots.clip = Some(ClipMode::Intersection);
            }
            session.invalidate_plan();
        }
    }
    if let Some(clip) = extract_clip(text) {
        if session.slots.clip != Some(clip) {
            session.slots.clip = Some(clip);
            session.invalidate_plan();
        }
    }
    if let Some(zooms) = extract_zooms(text) {
        let max_zoom = session
            .slots
            .source
            .as_deref()
            .and_then(source_max_zoom)
            .unwrap_or(20);
        if zooms.iter().any(|zoom| *zoom < 1 || *zoom > max_zoom) {
            session
                .notices
                .push(format!("这个图源只支持 1–{max_zoom} 级，请重新指定。"));
        } else if session.slots.zooms.as_ref() != Some(&zooms) {
            if zooms.iter().any(|zoom| *zoom <= 5) {
                session.notices.push(
                    "z1–z5 覆盖的地面范围很大，一个区县可能只占很少像素。级别按你说的来，没有改成别的。".into(),
                );
            }
            session.slots.zooms = Some(zooms);
            session.invalidate_plan();
        }
    } else if wants_default_zoom(text) {
        let zoom = settings.default_zoom.clamp(
            1,
            session
                .slots
                .source
                .as_deref()
                .and_then(source_max_zoom)
                .unwrap_or(22),
        );
        session.notices.push(format!(
            "按设置中的默认级别 z{zoom}。这不是从 1:1 万换算出来的。"
        ));
        if session.slots.zooms.as_deref() != Some(&[zoom]) {
            session.slots.zooms = Some(vec![zoom]);
            session.invalidate_plan();
        }
    }
    if session.slots.save_dir.is_none() {
        if let Some(path) =
            extract_path(text).or_else(|| llm.as_ref().and_then(|item| item.save_dir.clone()))
        {
            if looks_like_path(&path) {
                session.slots.save_dir = Some(path);
            }
        }
    } else if let Some(path) = extract_path(text) {
        if looks_like_path(&path) && session.slots.save_dir.as_deref() != Some(path.as_str()) {
            session.slots.save_dir = Some(path);
            session.invalidate_plan();
        }
    }
    if let Some(format) = extract_format(text) {
        if session.slots.format.as_deref() != Some(format.as_str()) {
            session.slots.format = Some(format);
            session.invalidate_plan();
        }
    }
    if let Some(compression) = extract_compression(text) {
        if session.slots.compression.as_deref() != Some(compression.as_str()) {
            session.slots.compression = Some(compression);
            session.invalidate_plan();
        }
    }
    if let Some(pyramid) = extract_pyramid(text) {
        session.slots.build_pyramid = Some(pyramid);
    }
    if let Some(overlays) = extract_overlays(text) {
        if session.slots.overlays.as_ref() != Some(&overlays) {
            session.slots.overlays = Some(overlays);
            session.invalidate_plan();
        }
    }
    if let Some(concurrency) = extract_concurrency(text) {
        if session.slots.concurrency != Some(concurrency) {
            session.slots.concurrency = Some(concurrency);
            session.invalidate_plan();
        }
    }
    if let Some(proxy) = extract_proxy(text) {
        let proxy = match proxy {
            ProxyChoice::Url(url) if url.is_empty() => {
                let url = if settings.proxy_url.trim().is_empty() {
                    "http://127.0.0.1:10808".to_string()
                } else {
                    settings.proxy_url.clone()
                };
                ProxyChoice::Url(url)
            }
            other => other,
        };
        if session.slots.proxy != Some(proxy.clone()) {
            session.slots.proxy = Some(proxy);
            session.invalidate_plan();
        }
    }
    if session.slots.clip == Some(ClipMode::Intersection)
        && session.slots.build_pyramid == Some(true)
    {
        session.slots.build_pyramid = Some(false);
        session.notices.push(
            "相交裁剪时不能建金字塔。CLI 禁止金字塔和裁剪同时使用，这里同样强制关闭。".into(),
        );
    }
    if wants_option_defaults(text) {
        accept_defaults(session, settings);
    }
}

fn accept_defaults(session: &mut Session, settings: &AppSettings) {
    if session.slots.format.is_none() {
        session.slots.format = Some("geotiff".into());
    }
    if session.slots.compression.is_none() {
        session.slots.compression = Some("lzw".into());
    }
    if session.slots.build_pyramid.is_none() || session.slots.clip == Some(ClipMode::Intersection) {
        session.slots.build_pyramid = Some(false);
    }
    if session.slots.overlays.is_none() {
        session.slots.overlays = Some(Vec::new());
    }
    if session.slots.concurrency.is_none() {
        let value = settings.default_concurrency.clamp(1, 100) as usize;
        session.slots.concurrency = Some(value);
    }
    if session.slots.proxy.is_none() {
        session.slots.proxy = Some(if settings.proxy_enabled {
            ProxyChoice::Url(settings.proxy_url.clone())
        } else {
            ProxyChoice::Off
        });
    }
    session.slots.options_accepted = true;
}

fn build_jobs(session: &Session) -> Result<Vec<SheetJob>, String> {
    let boundary = session.boundary.as_ref().ok_or("还没有行政区边界")?;
    match session.slots.extent {
        Some(ExtentMode::Sheets) => {
            let clip = match session.slots.clip {
                Some(ClipMode::FullFrame) => SheetClip::FullFrame,
                Some(ClipMode::Intersection) => SheetClip::Intersection,
                None => return Err("还没有选择整幅还是相交裁剪".into()),
            };
            let mut jobs = map_sheet::jobs_for_polygons(&boundary.polygons, clip)?;
            jobs.sort_by(|left, right| left.frame.number.cmp(&right.frame.number));
            Ok(jobs)
        }
        Some(ExtentMode::Single) => {
            let (west, south, east, north) =
                polygon_bbox(&boundary.polygons).ok_or("行政区边界为空")?;
            let rings = boundary
                .polygons
                .iter()
                .flat_map(|polygon| polygon.iter().cloned())
                .collect::<Vec<_>>();
            Ok(vec![SheetJob {
                frame: map_sheet::SheetFrame {
                    number: boundary.adcode.clone(),
                    west,
                    south,
                    east,
                    north,
                },
                rings: Some(rings),
            }])
        }
        None => Err("还没有确定范围方式".into()),
    }
}

fn estimate_jobs(
    session: &Session,
    jobs: &[SheetJob],
    settings: &AppSettings,
) -> Result<EstimateSummary, String> {
    let mut tile_count = 0_u64;
    let mut tile_download_mb = 0.0;
    let mut estimated_output_mb = 0.0;
    let mut memory_warning = false;
    for job in jobs {
        let request = request_for_job(session, settings, job)?;
        let estimate = commands::estimate_download_with_settings(
            request.bounds,
            request.zoom,
            request.zoom_max,
            Some(request.format.clone()),
            Some(request.crop_to_shape),
            request.zoom_levels.clone(),
            Some(request.source.clone()),
            Some(request.build_pyramid),
            Some(request.compression.clone()),
            request.polygon.as_deref(),
            settings,
        );
        tile_count = tile_count.saturating_add(u64::from(estimate.tile_count));
        tile_download_mb += estimate.tile_download_mb;
        estimated_output_mb += estimate.estimated_output_mb;
        if estimate
            .budget_check
            .as_ref()
            .is_some_and(|item| !item.allowed)
        {
            memory_warning = true;
        }
    }
    let mut warnings = Vec::new();
    if settings.tile_count_warning > 0 && tile_count > settings.tile_count_warning {
        warnings.push(format!(
            "合计 {} 个瓦片，超过预警阈值 {}。这只是提示，不是下载上限。",
            tile_count, settings.tile_count_warning
        ));
    }
    if memory_warning {
        warnings.push("有的图幅触及内存预算预警。这只提示，不阻止下载。".into());
    }
    Ok(EstimateSummary {
        tile_count,
        tile_download_mb,
        estimated_output_mb,
        warnings,
    })
}

fn planned_tasks(session: &Session) -> Result<Vec<PlannedTask>, String> {
    let settings = live_settings_or_default();
    let jobs = if session.jobs.is_empty() {
        build_jobs(session)?
    } else {
        session.jobs.clone()
    };
    let source_id = session.slots.source.clone().ok_or("还没有图源")?;
    let source_name = source_label(&source_id);
    let mut tasks = Vec::new();
    for job in &jobs {
        let request = request_for_job(session, &settings, job)?;
        let zoom = request.zoom;
        let task_name = if session.slots.extent == Some(ExtentMode::Sheets) {
            format!(
                "{} {} z{zoom}",
                session
                    .boundary
                    .as_ref()
                    .map(|item| item.name.as_str())
                    .unwrap_or("图幅"),
                job.frame.number
            )
        } else {
            format!(
                "{} z{zoom}",
                session
                    .boundary
                    .as_ref()
                    .map(|item| item.name.as_str())
                    .unwrap_or("行政区")
            )
        };
        tasks.push(PlannedTask {
            task_name,
            source_name: source_name.clone(),
            request,
        });
    }
    if tasks.is_empty() {
        return Err("没有可下载的图幅".into());
    }
    Ok(tasks)
}

fn live_settings_or_default() -> AppSettings {
    SettingsManager::new()
        .and_then(|manager| manager.get())
        .unwrap_or_default()
}

fn request_for_job(
    session: &Session,
    settings: &AppSettings,
    job: &SheetJob,
) -> Result<DownloadRequest, String> {
    let mut zooms = session.slots.zooms.clone().ok_or("还没有缩放级别")?;
    zooms.sort_unstable();
    zooms.dedup();
    if zooms.is_empty() {
        return Err("还没有缩放级别".into());
    }
    let zoom = zooms[0];
    let zoom_max = zooms.last().copied().filter(|item| *item > zoom);
    let format = session
        .slots
        .format
        .clone()
        .unwrap_or_else(|| "geotiff".into());
    let crop = job.rings.is_some() && matches!(format.as_str(), "geotiff" | "png" | "tiles");
    if job.rings.is_some() && !crop {
        return Err(
            "相交裁剪目前只支持 GeoTIFF、PNG 或瓦片目录。请改格式，或改成完整标准图框。".into(),
        );
    }
    let polygon = job
        .rings
        .as_ref()
        .filter(|_| crop)
        .map(|rings| to_polygon(rings));
    let pyramid = session.slots.build_pyramid.unwrap_or(false) && !crop && format == "geotiff";
    let compression = if format == "geotiff" {
        session
            .slots
            .compression
            .clone()
            .unwrap_or_else(|| "lzw".into())
    } else {
        "none".into()
    };
    let overlays = session.slots.overlays.clone().unwrap_or_default();
    let ext = extension_for(&format);
    let file_name = if session.slots.extent == Some(ExtentMode::Sheets) {
        if zooms.len() == 1 {
            format!("{}_z{zoom}.{ext}", job.frame.number)
        } else {
            format!("{}.{ext}", job.frame.number)
        }
    } else if zooms.len() == 1 {
        format!(
            "{}_z{zoom}.{ext}",
            session
                .boundary
                .as_ref()
                .map(|item| item.adcode.as_str())
                .unwrap_or("district")
        )
    } else {
        format!(
            "{}.{ext}",
            session
                .boundary
                .as_ref()
                .map(|item| item.adcode.as_str())
                .unwrap_or("district")
        )
    };
    let save_dir = session.slots.save_dir.clone().ok_or("还没有保存目录")?;
    Ok(DownloadRequest {
        bounds: Bounds {
            north: job.frame.north,
            south: job.frame.south,
            east: job.frame.east,
            west: job.frame.west,
        },
        zoom,
        zoom_max,
        zoom_levels: Some(zooms),
        source: session
            .slots
            .source
            .clone()
            .unwrap_or_else(|| "google_satellite".into()),
        format,
        proxy: match &session.slots.proxy {
            Some(ProxyChoice::Url(url)) if !url.trim().is_empty() => Some(url.clone()),
            _ => None,
        },
        crop_to_shape: crop,
        polygon,
        tianditu_token: settings.tianditu_token.clone(),
        save_path: Some(join_dir(&save_dir, &file_name)),
        concurrency: session
            .slots
            .concurrency
            .unwrap_or(settings.default_concurrency.clamp(1, 100) as usize)
            .clamp(1, 100),
        compression,
        build_pyramid: pyramid,
        generate_sidecars: false,
        overlay_sources: (!overlays.is_empty()).then_some(overlays),
    })
}

fn plan_card(session: &Session, settings: &AppSettings) -> Option<PlanCard> {
    if session.estimate.is_none() || session.boundary.is_none() {
        return None;
    }
    let boundary = session.boundary.as_ref()?;
    let estimate = session.estimate.as_ref()?;
    let zooms = session.slots.zooms.clone()?;
    let source_id = session.slots.source.clone()?;
    let clip = session.slots.clip.unwrap_or(ClipMode::Intersection);
    let format = session
        .slots
        .format
        .clone()
        .unwrap_or_else(|| "geotiff".into());
    let pyramid = session.slots.build_pyramid.unwrap_or(false)
        && clip != ClipMode::Intersection
        && format == "geotiff";
    let numbers: Vec<String> = session
        .jobs
        .iter()
        .map(|job| job.frame.number.clone())
        .collect();
    let ext = extension_for(&format);
    let zoom = zooms[0];
    let example = numbers
        .first()
        .map(|number| {
            if zooms.len() == 1 {
                format!("{number}_z{zoom}.{ext}")
            } else {
                format!("z{zoom}/{number}_z{zoom}.{ext}")
            }
        })
        .unwrap_or_else(|| format!("{{sheetNumber}}_z{zoom}.{ext}"));
    Some(PlanCard {
        place_name: boundary.name.clone(),
        adcode: boundary.adcode.clone(),
        boundary_note: DATAV_NOTE.into(),
        source_id: source_id.clone(),
        source_name: source_label(&source_id),
        layout: if session.slots.extent == Some(ExtentMode::Single) {
            "single"
        } else {
            "sheets"
        }
        .into(),
        clip: match clip {
            ClipMode::FullFrame => "full_frame",
            ClipMode::Intersection => "intersection",
        }
        .into(),
        zooms,
        format,
        compression: session
            .slots
            .compression
            .clone()
            .unwrap_or_else(|| "lzw".into()),
        build_pyramid: pyramid,
        pyramid_note: pyramid_note(clip, pyramid),
        overlays: session.slots.overlays.clone().unwrap_or_default(),
        concurrency: session
            .slots
            .concurrency
            .unwrap_or(settings.default_concurrency.clamp(1, 100) as usize),
        batch_limit: BATCH_LIMIT,
        naming_example: example,
        save_dir: session.slots.save_dir.clone().unwrap_or_default(),
        proxy_label: proxy_label(&session.slots.proxy, &source_id),
        missing_tile_label: missing_label(settings),
        login_note: LOGIN_NOTE.into(),
        legal_note: LEGAL_NOTE.into(),
        sheet_count: numbers.len(),
        sheet_numbers: numbers,
        tile_count: estimate.tile_count,
        tile_download_mb: estimate.tile_download_mb,
        estimated_output_mb: estimate.estimated_output_mb,
        estimate_note: ESTIMATE_NOTE.into(),
        warnings: estimate.warnings.clone(),
    })
}

fn render_plan(card: &PlanCard) -> String {
    let shown: Vec<&str> = card
        .sheet_numbers
        .iter()
        .take(12)
        .map(String::as_str)
        .collect();
    let more = if card.sheet_numbers.len() > shown.len() {
        format!(" 等共 {} 幅", card.sheet_numbers.len())
    } else {
        String::new()
    };
    let overlay = if card.overlays.is_empty() {
        "无".to_string()
    } else {
        card.overlays.join("、")
    };
    let clip = match card.clip.as_str() {
        "full_frame" => "完整标准图框",
        _ if card.layout == "single" => "整个行政区合成一张，并按边界裁剪",
        _ => "只保留与行政区相交的部分",
    };
    let layout = if card.layout == "sheets" {
        format!("GB/T 13989 1:1 万标准分幅，共 {} 幅", card.sheet_count)
    } else {
        "整个行政区一张图".into()
    };
    format!(
        "条件已经齐，尚未开始下载。\n\n地点：{}（adcode {}）\n{}\n图源：{}（{}）\n范围：{layout}\n取幅：{clip}\n级别：z{}。{}\n格式：{}，压缩 {}。{}\n叠加：{overlay}\n并发：每个任务 {}。桌面默认是 {}，CLI 默认是 4。图幅之间最多同时 {} 个任务。\n文件名示例：{}\n保存到：{}\n代理：{}\n缺瓦片：{}\n{}\n{}\n\n图幅号：{}{more}\n估算：{} 个瓦片，下载流量约 {:.1} MB，输出约 {:.1} MB。{}\n{}\n{}",
        card.place_name,
        card.adcode,
        card.boundary_note,
        card.source_name,
        card.source_id,
        card.zooms.iter().map(|zoom| zoom.to_string()).collect::<Vec<_>>().join("、"),
        SUGGESTED_ZOOM_NOTE,
        card.format,
        card.compression.to_uppercase(),
        card.pyramid_note,
        card.concurrency,
        30,
        card.batch_limit,
        card.naming_example,
        card.save_dir,
        card.proxy_label,
        card.missing_tile_label,
        card.login_note,
        card.legal_note,
        shown.join("、"),
        card.tile_count,
        card.tile_download_mb,
        card.estimated_output_mb,
        card.estimate_note,
        if card.warnings.is_empty() { String::new() } else { format!("预警：{}\n", card.warnings.join("；")) },
        "回复「确认下载」后才会创建任务。改级别或裁剪方式会重新估算。"
    )
}

fn options_prompt(session: &Session, settings: &AppSettings) -> String {
    let concurrency = settings.default_concurrency.clamp(1, 100);
    let proxy = if settings.proxy_enabled {
        format!(
            "当前设置已启用代理 {}。回复「其他默认」会沿用它。",
            settings.proxy_url
        )
    } else if session
        .slots
        .source
        .as_deref()
        .is_some_and(|item| item.starts_with("google"))
    {
        "当前没有启用代理。在中国大陆访问 Google 瓦片经常需要本地代理，例如 http://127.0.0.1:10808。回复「其他默认」表示这次不使用代理；要使用就说「使用代理」。".to_string()
    } else {
        "当前没有启用代理。回复「其他默认」表示不使用代理。".to_string()
    };
    let pyramid = if session.slots.clip == Some(ClipMode::Intersection) {
        "金字塔：关闭。相交裁剪时强制关闭，因为 CLI 禁止金字塔和裁剪同时打开，这里保持一致。"
    } else {
        "金字塔：默认关闭。整幅 GeoTIFF 可以说「打开金字塔」。"
    };
    let naming = if session.slots.extent == Some(ExtentMode::Single) {
        let zoom = session
            .slots
            .zooms
            .as_ref()
            .and_then(|levels| levels.first())
            .copied()
            .unwrap_or(0);
        let code = session
            .boundary
            .as_ref()
            .map(|item| item.adcode.as_str())
            .unwrap_or("adcode");
        format!("命名：{code}_z{zoom}.tif。这次是整个行政区一张，不是 1:1 万分幅。")
    } else {
        "命名：{sheetNumber}_z{zoom}.tif，例如 H48G053071_z17.tif".to_string()
    };
    let batch_note = if session.slots.extent == Some(ExtentMode::Single) {
        "只创建 1 个任务。".to_string()
    } else {
        format!("多个图幅最多同时 {BATCH_LIMIT} 个任务。")
    };
    format!(
        "还有这些条件和桌面下载一致，请确认。回复「其他默认」即接受，或指出要改的项。\n\n格式：GeoTIFF\n压缩：LZW\n{pyramid}\n叠加：无\n{naming}\n并发：每个任务 {concurrency}（设置中的桌面默认；CLI 默认是 4）。{batch_note}\n{}\n{}\n{}",
        missing_label(settings),
        proxy,
        LOGIN_NOTE
    )
}

fn boundary_announcement(session: &mut Session) -> String {
    if session.announced_boundary {
        return String::new();
    }
    session.announced_boundary = true;
    match &session.boundary {
        Some(boundary) => format!(
            "已匹配「{}」（adcode {}）。{DATAV_NOTE}\n\n",
            boundary.name, boundary.adcode
        ),
        None => String::new(),
    }
}

fn with_notices(session: &mut Session, body: String, effect: Effect) -> Step {
    let notices = std::mem::take(&mut session.notices);
    let reply = if notices.is_empty() {
        body
    } else {
        format!("{}\n\n{body}", notices.join("\n"))
    };
    Step { reply, effect }
}

fn missing_label(settings: &AppSettings) -> String {
    let action = match settings.empty_tile_probe_action {
        EmptyTileProbeAction::Continue => "继续（continue）",
        EmptyTileProbeAction::Ask => "先询问（ask）",
        EmptyTileProbeAction::Cancel => "取消创建（cancel）",
    };
    format!(
        "缺瓦片按桌面设置：最高级中心瓦片若探测为空，将{action}；自动导出最低成功率为 {:.0}%。低于该比例时任务暂停，不直接导出。CLI 的 allow_missing 默认关闭，桌面端没有这个开关。",
        settings.min_export_success_ratio * 100.0
    )
}

fn pyramid_note(clip: ClipMode, enabled: bool) -> String {
    if clip == ClipMode::Intersection {
        "已关闭。相交裁剪不建金字塔。".into()
    } else if enabled {
        "打开。输出体积里的金字塔增量也是粗算。".into()
    } else {
        "关闭。".into()
    }
}

fn proxy_label(proxy: &Option<ProxyChoice>, source: &str) -> String {
    match proxy {
        Some(ProxyChoice::Url(url)) => format!("使用 {url}"),
        Some(ProxyChoice::Off) if source.starts_with("google") => {
            "不使用代理。Google 在中国大陆经常需要代理，这是你确认过的选择。".into()
        }
        Some(ProxyChoice::Off) => "不使用代理".into(),
        None => "未选择".into(),
    }
}

fn source_label(id: &str) -> String {
    crate::config::get_tile_sources(None)
        .get(id)
        .map(|source| source.name.clone())
        .unwrap_or_else(|| id.to_string())
}

fn source_max_zoom(id: &str) -> Option<u8> {
    crate::config::get_tile_sources(None)
        .get(id)
        .map(|source| source.max_zoom)
}

fn extension_for(format: &str) -> &'static str {
    match format {
        "png" => "png",
        "jpeg" => "jpg",
        "mbtiles" => "mbtiles",
        "gpkg" => "gpkg",
        "tiles" => "tiles",
        _ => "tif",
    }
}

fn join_dir(dir: &str, file: &str) -> String {
    let dir = dir.trim().trim_end_matches(['/', '\\']);
    if dir.len() == 2 && dir.as_bytes()[1] == b':' {
        return format!("{dir}\\{file}");
    }
    if dir.contains('\\') && !dir.contains('/') {
        format!("{dir}\\{file}")
    } else {
        format!("{dir}/{file}")
    }
}

fn unique_path(path: &str) -> String {
    if !std::path::Path::new(path).exists() {
        return path.to_string();
    }
    let original = std::path::Path::new(path);
    let stem = original
        .file_stem()
        .and_then(|item| item.to_str())
        .unwrap_or("map");
    let ext = original
        .extension()
        .and_then(|item| item.to_str())
        .unwrap_or("tif");
    let parent = original
        .parent()
        .unwrap_or_else(|| std::path::Path::new("."));
    for index in 2..1000 {
        let candidate = parent.join(format!("{stem}_{index}.{ext}"));
        if !candidate.exists() {
            return candidate.to_string_lossy().into_owned();
        }
    }
    path.to_string()
}

fn to_polygon(rings: &[Vec<[f64; 2]>]) -> Vec<Vec<PolygonCoord>> {
    rings
        .iter()
        .map(|ring| {
            ring.iter()
                .map(|point| PolygonCoord {
                    lng: point[0],
                    lat: point[1],
                })
                .collect()
        })
        .collect()
}

fn polygon_bbox(polygons: &[Vec<Vec<[f64; 2]>>]) -> Option<(f64, f64, f64, f64)> {
    let mut west = f64::MAX;
    let mut south = f64::MAX;
    let mut east = f64::MIN;
    let mut north = f64::MIN;
    for ring in polygons.iter().filter_map(|polygon| polygon.first()) {
        for point in ring {
            west = west.min(point[0]);
            east = east.max(point[0]);
            south = south.min(point[1]);
            north = north.max(point[1]);
        }
    }
    (west < east && south < north).then_some((west, south, east, north))
}

fn sheets_geojson(session: &Session) -> Value {
    let features = session.jobs.iter().map(|job| {
        let geometry = match &job.rings {
            Some(rings) if rings.len() == 1 => json!({"type": "Polygon", "coordinates": rings}),
            Some(rings) => json!({"type": "MultiPolygon", "coordinates": rings.iter().map(|ring| vec![ring]).collect::<Vec<_>>()}),
            None => json!({
                "type": "Polygon",
                "coordinates": [[
                    [job.frame.west, job.frame.south],
                    [job.frame.east, job.frame.south],
                    [job.frame.east, job.frame.north],
                    [job.frame.west, job.frame.north],
                    [job.frame.west, job.frame.south]
                ]]
            }),
        };
        json!({
            "type": "Feature",
            "properties": {
                "sheetNumber": job.frame.number,
                "standard": map_sheet::STANDARD,
                "scale": "1:10000",
                "adcode": session.boundary.as_ref().map(|item| item.adcode.as_str()).unwrap_or(""),
                "boundaryNote": DATAV_NOTE
            },
            "geometry": geometry
        })
    }).collect::<Vec<_>>();
    json!({"type": "FeatureCollection", "features": features})
}

fn sheets_csv(session: &Session) -> String {
    let mut csv = String::from("sheetNumber,west,south,east,north\n");
    for job in &session.jobs {
        csv.push_str(&format!(
            "{},{},{},{},{}\n",
            job.frame.number, job.frame.west, job.frame.south, job.frame.east, job.frame.north
        ));
    }
    csv
}

impl Session {
    fn fingerprint(&self) -> String {
        format!(
            "{:?}|{:?}|{:?}|{:?}|{:?}|{:?}|{:?}|{:?}|{:?}|{:?}|{:?}|{:?}|{}",
            self.slots.place,
            self.boundary.as_ref().map(|item| &item.adcode),
            self.slots.source,
            self.slots.extent,
            self.slots.clip,
            self.slots.zooms,
            self.slots.save_dir,
            self.slots.format,
            self.slots.compression,
            self.slots.build_pyramid,
            self.slots.overlays,
            self.slots.concurrency,
            proxy_fp(&self.slots.proxy),
        )
    }

    fn estimate_matches(&self) -> bool {
        self.estimate.is_some() && self.estimate_fp.as_deref() == Some(self.fingerprint().as_str())
    }

    fn invalidate_plan(&mut self) {
        self.jobs.clear();
        self.estimate = None;
        self.estimate_fp = None;
        if self.phase != Phase::Started {
            self.phase = Phase::Collecting;
        }
    }
}

fn proxy_fp(proxy: &Option<ProxyChoice>) -> String {
    match proxy {
        Some(ProxyChoice::Off) => "off".into(),
        Some(ProxyChoice::Url(url)) => format!("url:{url}"),
        None => "none".into(),
    }
}

fn phase_name(phase: Phase) -> &'static str {
    match phase {
        Phase::Collecting => "collecting",
        Phase::AwaitingConfirm => "awaiting_confirm",
        Phase::Started => "started",
    }
}

fn place_query_from_text(text: &str) -> Option<String> {
    extract_adcode(text).or_else(|| extract_place(text))
}

fn extract_adcode(text: &str) -> Option<String> {
    let chars: Vec<char> = text.chars().collect();
    let mut index = 0;
    while index < chars.len() {
        if chars[index].is_ascii_digit() {
            let start = index;
            while index < chars.len() && chars[index].is_ascii_digit() {
                index += 1;
            }
            if index - start == 6 {
                return Some(chars[start..index].iter().collect());
            }
        } else {
            index += 1;
        }
    }
    None
}

fn extract_place(text: &str) -> Option<String> {
    let mut best: Option<String> = None;
    for region in admin::get_provinces() {
        for form in province_forms(&region.name) {
            if let Some(index) = text.find(&form) {
                let chain = read_admin_chain(&text[index..]);
                if chain.chars().count() >= 2
                    && best
                        .as_ref()
                        .map(|item| chain.chars().count() > item.chars().count())
                        .unwrap_or(true)
                {
                    best = Some(chain);
                }
            }
        }
    }
    best.or_else(|| extract_district_token(text))
}

fn province_forms(name: &str) -> Vec<String> {
    let mut forms = vec![name.to_string()];
    let stripped = strip_suffix(name);
    if stripped != name && stripped.chars().count() >= 2 {
        forms.push(stripped);
    }
    forms
}

fn strip_suffix(name: &str) -> String {
    const SUFFIXES: &[&str] = &[
        "维吾尔自治区",
        "壮族自治区",
        "回族自治区",
        "特别行政区",
        "自治区",
        "地区",
        "省",
        "市",
        "区",
        "县",
        "旗",
        "盟",
        "州",
    ];
    for suffix in SUFFIXES {
        if let Some(stripped) = name.strip_suffix(suffix) {
            if !stripped.is_empty() {
                return stripped.to_string();
            }
        }
    }
    name.to_string()
}

fn read_admin_chain(text: &str) -> String {
    let chars: Vec<char> = text.chars().collect();
    let mut found = 0;
    let mut cursor = 1;
    while cursor <= chars.len() && cursor <= 18 && is_cjk(chars[cursor - 1]) {
        let piece: String = chars[..cursor].iter().collect();
        if piece.chars().count() >= 2 && ends_with_admin_suffix(&piece) {
            found = cursor;
        }
        cursor += 1;
    }
    chars[..found].iter().collect()
}

fn ends_with_admin_suffix(text: &str) -> bool {
    [
        "特别行政区",
        "自治区",
        "地区",
        "省",
        "市",
        "区",
        "县",
        "旗",
        "盟",
        "州",
    ]
    .iter()
    .any(|suffix| text.ends_with(suffix))
}

fn extract_district_token(text: &str) -> Option<String> {
    let chars: Vec<char> = text.chars().collect();
    let mut best: Option<String> = None;
    for index in 0..chars.len() {
        if !matches!(chars[index], '区' | '县' | '旗') {
            continue;
        }
        let mut start = index;
        while start > 0 && index - start < 8 && is_cjk(chars[start - 1]) {
            start -= 1;
        }
        while start <= index {
            let token: String = chars[start..=index].iter().collect();
            if token.chars().count() >= 2
                && !token
                    .chars()
                    .any(|ch| "要下载请帮想把的按用生成格网图幅完整标准框行政行".contains(ch))
                && best
                    .as_ref()
                    .map(|item| token.chars().count() > item.chars().count())
                    .unwrap_or(true)
            {
                best = Some(token);
            }
            start += 1;
        }
    }
    best
}

fn is_cjk(ch: char) -> bool {
    ('\u{4e00}'..='\u{9fff}').contains(&ch)
}

fn extract_source(text: &str) -> Option<String> {
    let lower = text.to_ascii_lowercase();
    if lower.contains("google_hybrid")
        || text.contains("谷歌混合")
        || (text.contains("谷歌") && text.contains("混合"))
    {
        return Some("google_hybrid".into());
    }
    if lower.contains("google_map")
        || text.contains("谷歌地图")
        || (text.contains("谷歌") && text.contains("地图"))
    {
        return Some("google_map".into());
    }
    if lower.contains("google_satellite")
        || text.contains("谷歌卫星")
        || text.contains("谷歌影像")
        || text.contains("谷歌")
        || lower.contains("google")
    {
        return Some("google_satellite".into());
    }
    None
}

fn extract_extent(text: &str) -> Option<ExtentMode> {
    if ["不分幅", "合成一张", "整区一张", "一张图"]
        .iter()
        .any(|item| text.contains(item))
    {
        return Some(ExtentMode::Single);
    }
    let compact: String = text.chars().filter(|ch| !ch.is_whitespace()).collect();
    if [
        "1:1万",
        "1：1万",
        "1:10000",
        "1：10000",
        "1:10,000",
        "万分之一",
        "13989",
        "标准分幅",
        "图幅",
        "格网",
        "分幅",
    ]
    .iter()
    .any(|item| compact.contains(item) || text.contains(item))
    {
        return Some(ExtentMode::Sheets);
    }
    None
}

fn extract_clip(text: &str) -> Option<ClipMode> {
    if text.contains("不裁")
        || text.contains("完整")
        || text.contains("整幅")
        || text.contains("全幅")
        || text.contains("标准图框")
    {
        if !text.contains("不要完整") && !text.contains("不是整幅") {
            return Some(ClipMode::FullFrame);
        }
    }
    if text.contains("相交")
        || text.contains("裁")
        || text.contains("区内")
        || text.contains("边界内")
        || text.contains("只保留")
    {
        return Some(ClipMode::Intersection);
    }
    None
}

fn extract_zooms(text: &str) -> Option<Vec<u8>> {
    let chars: Vec<char> = text.chars().collect();
    let lower: Vec<char> = text.to_ascii_lowercase().chars().collect();
    let mut found = Vec::new();
    let mut index = 0;
    while index < lower.len() {
        let zoom_word = lower[index..].starts_with(&['z', 'o', 'o', 'm']);
        let z_word = lower[index] == 'z'
            && !zoom_word
            && (index + 1 == lower.len() || !lower[index + 1].is_ascii_alphabetic());
        if zoom_word || z_word {
            let mut cursor = index + if zoom_word { 4 } else { 1 };
            if zoom_word && cursor < lower.len() && lower[cursor].is_ascii_alphabetic() {
                index += 1;
                continue;
            }
            while cursor < chars.len() && chars[cursor].is_whitespace() {
                cursor += 1;
            }
            if let Some((value, next)) = read_u8(&chars, cursor) {
                if (1..=22).contains(&value) {
                    found.push(value);
                }
                index = next;
                continue;
            }
        }
        index += 1;
    }
    for position in 0..chars.len() {
        if chars[position] != '级' {
            continue;
        }
        let mut end = position;
        while end > 0 && chars[end - 1].is_whitespace() {
            end -= 1;
        }
        let Some((high, start)) = read_u8_before(&chars, end) else {
            continue;
        };
        if !(1..=22).contains(&high) {
            continue;
        }
        let mut cursor = start;
        while cursor > 0 && chars[cursor - 1].is_whitespace() {
            cursor -= 1;
        }
        if cursor > 0 && matches!(chars[cursor - 1], '到' | '至' | '-' | '~' | '—' | '－') {
            cursor -= 1;
            while cursor > 0 && chars[cursor - 1].is_whitespace() {
                cursor -= 1;
            }
            if let Some((low, _)) = read_u8_before(&chars, cursor) {
                if (1..=22).contains(&low) && low <= high {
                    found.extend(low..=high);
                    continue;
                }
            }
        }
        found.push(high);
    }
    if found.is_empty() {
        None
    } else {
        found.sort_unstable();
        found.dedup();
        Some(found)
    }
}

fn read_u8(chars: &[char], start: usize) -> Option<(u8, usize)> {
    let mut end = start;
    while end < chars.len() && end - start < 2 && chars[end].is_ascii_digit() {
        end += 1;
    }
    if end == start || (end < chars.len() && chars[end].is_ascii_digit()) {
        return None;
    }
    let value = chars[start..end].iter().collect::<String>().parse().ok()?;
    Some((value, end))
}

fn read_u8_before(chars: &[char], end: usize) -> Option<(u8, usize)> {
    let mut start = end;
    while start > 0 && end - start < 2 && chars[start - 1].is_ascii_digit() {
        start -= 1;
    }
    if start == end || (start > 0 && chars[start - 1].is_ascii_digit()) {
        return None;
    }
    let value = chars[start..end].iter().collect::<String>().parse().ok()?;
    Some((value, start))
}

fn wants_default_zoom(text: &str) -> bool {
    text.contains("默认级别") || text.contains("默认缩放")
}

fn extract_path(text: &str) -> Option<String> {
    for marker in ["保存到", "保存至", "下载到", "下到", "存到", "保存目录"] {
        let Some(index) = text.find(marker) else {
            continue;
        };
        let rest = text[index + marker.len()..]
            .trim()
            .trim_start_matches(|ch: char| "：:为是 ".contains(ch));
        if let Some(drive) = normalize_drive_token(rest) {
            return Some(drive);
        }
        let path = trim_path(rest);
        if looks_like_path(&path) {
            return Some(path);
        }
    }
    normalize_drive_token(text)
}

fn normalize_drive_token(text: &str) -> Option<String> {
    let chars: Vec<char> = text.trim().chars().collect();
    let start = chars.iter().position(|ch| {
        ch.is_ascii_alphabetic() && !ch.is_lowercase() || ch.is_ascii_alphabetic()
    })?;
    let letter = chars.get(start)?.to_ascii_uppercase();
    if !letter.is_ascii_uppercase() {
        return None;
    }
    match chars.get(start + 1).copied() {
        Some('盘') => Some(format!("{letter}:\\")),
        Some(':') => {
            let rest: String = chars[start + 2..].iter().collect();
            let rest = trim_path(&rest);
            if rest.is_empty() || rest == "\\" || rest == "/" {
                Some(format!("{letter}:\\"))
            } else if rest.starts_with('\\') || rest.starts_with('/') {
                Some(format!("{letter}:{rest}"))
            } else {
                Some(format!("{letter}:\\{rest}"))
            }
        }
        _ => None,
    }
}

fn implied_single_extent(text: &str) -> bool {
    extract_extent(text).is_none()
        && extract_zooms(text).is_some()
        && place_query_from_text(text).is_some()
}

fn trim_path(raw: &str) -> String {
    let end = raw
        .char_indices()
        .find(|(_, ch)| is_cjk(*ch))
        .map(|(index, _)| index)
        .unwrap_or(raw.len());
    raw[..end]
        .trim()
        .trim_end_matches(|ch: char| matches!(ch, ',' | '，' | '。' | '；' | ';'))
        .to_string()
}

fn looks_like_path(path: &str) -> bool {
    let path = path.trim();
    path.starts_with('/')
        || path.starts_with("~/")
        || path.starts_with('\\')
        || (path.len() >= 3
            && path.as_bytes()[0].is_ascii_alphabetic()
            && (path[1..].starts_with(":\\") || path[1..].starts_with(":/")))
}

fn extract_format(text: &str) -> Option<String> {
    let lower = text.to_ascii_lowercase();
    if lower.contains("mbtiles") {
        return Some("mbtiles".into());
    }
    if lower.contains("gpkg") {
        return Some("gpkg".into());
    }
    if lower.contains("png") {
        return Some("png".into());
    }
    if lower.contains("jpeg") || lower.contains("jpg") {
        return Some("jpeg".into());
    }
    if lower.contains("geotiff") || text.contains("GeoTIFF") || lower.contains("tiff") {
        return Some("geotiff".into());
    }
    None
}

fn extract_compression(text: &str) -> Option<String> {
    let lower = text.to_ascii_lowercase();
    if lower.contains("jpeg75") {
        return Some("jpeg75".into());
    }
    if lower.contains("deflate") {
        return Some("deflate".into());
    }
    if lower.contains("lzw") {
        return Some("lzw".into());
    }
    if text.contains("不压缩") {
        return Some("none".into());
    }
    None
}

fn extract_pyramid(text: &str) -> Option<bool> {
    if !text.contains("金字塔") {
        return None;
    }
    if text.contains("不建")
        || text.contains("不要")
        || text.contains("关闭")
        || text.contains("关掉")
    {
        Some(false)
    } else if text.contains("打开")
        || text.contains("开启")
        || text.contains("需要")
        || text.contains("建立")
    {
        Some(true)
    } else {
        None
    }
}

fn extract_overlays(text: &str) -> Option<Vec<String>> {
    if text.contains("无叠加")
        || text.contains("不要叠加")
        || text.contains("不要注记")
        || text.contains("不叠加")
    {
        return Some(Vec::new());
    }
    if text.contains("天地图影像注记") || text.contains("影像注记") {
        return Some(vec!["tianditu_satellite_label".into()]);
    }
    None
}

fn extract_concurrency(text: &str) -> Option<usize> {
    let marker = text.find("并发")?;
    let rest = text[marker + "并发".len()..].trim_start_matches(|ch: char| "：:数 ".contains(ch));
    let digits: String = rest.chars().take_while(|ch| ch.is_ascii_digit()).collect();
    let value = digits.parse::<usize>().ok()?;
    (1..=100).contains(&value).then_some(value)
}

fn extract_proxy(text: &str) -> Option<ProxyChoice> {
    if text.contains("不用代理")
        || text.contains("不使用代理")
        || text.contains("不要代理")
        || text.contains("直连")
    {
        return Some(ProxyChoice::Off);
    }
    if let Some(url) = extract_http_url(text) {
        if text.contains("代理") {
            return Some(ProxyChoice::Url(url));
        }
    }
    if text.contains("使用代理")
        || text.contains("开代理")
        || text.contains("走代理")
        || text.contains("用代理")
    {
        return Some(ProxyChoice::Url(String::new()));
    }
    None
}

fn extract_http_url(text: &str) -> Option<String> {
    let start = text.find("http://").or_else(|| text.find("https://"))?;
    let rest = &text[start..];
    let end = rest.find(char::is_whitespace).unwrap_or(rest.len());
    Some(
        rest[..end]
            .trim_end_matches(|ch: char| matches!(ch, '，' | '。' | '；' | ',' | ';'))
            .to_string(),
    )
}

fn wants_option_defaults(text: &str) -> bool {
    [
        "其他默认",
        "其余默认",
        "其它默认",
        "都默认",
        "全部默认",
        "按默认",
        "条件默认",
        "参数默认",
        "按你说的",
    ]
    .iter()
    .any(|item| text.contains(item))
        || text.trim() == "默认"
}

fn is_explicit_confirm(text: &str) -> bool {
    let compact: String = text.chars().filter(|ch| !ch.is_whitespace()).collect();
    [
        "确认下载",
        "开始下载",
        "确认开始下载",
        "确认开始",
        "就按这个下",
        "按这个下载",
        "可以开始下载",
    ]
    .iter()
    .any(|item| compact.contains(item))
        || matches!(compact.as_str(), "确认" | "确认吧" | "确定下载")
}

fn should_ask_model(text: &str) -> bool {
    text.chars().count() >= 12 && !is_explicit_confirm(text)
}

async fn interpret_with_model(
    settings: &AppSettings,
    text: &str,
) -> (Option<LlmDelta>, Option<String>) {
    let model = settings.download_agent_model.trim();
    if model.is_empty() {
        return (
            None,
            Some("还没有填写本地模型名。这一轮用内置规则理解。".into()),
        );
    }
    let key = tokio::task::spawn_blocking(stored_api_key)
        .await
        .ok()
        .and_then(Result::ok)
        .flatten();
    match request_interpretation(&settings.download_agent_base_url, model, key.as_deref(), text).await {
        Ok(delta) => (Some(delta), None),
        Err(err) => (
            None,
            Some(format!("本地模型没有连上（{err}）。这一轮按内置规则理解。图幅、估算和确认下载仍由本机完成。")),
        ),
    }
}

async fn request_interpretation(
    base: &str,
    model: &str,
    key: Option<&str>,
    text: &str,
) -> Result<LlmDelta, String> {
    let client = reqwest::Client::builder()
        .connect_timeout(Duration::from_secs(2))
        .timeout(Duration::from_secs(20))
        .build()
        .map_err(|err| err.to_string())?;
    let body = json!({
        "model": model,
        "temperature": 0,
        "messages": [
            {"role": "system", "content": "你只输出 JSON，用来辅助 GeoD 对话下载提取槽位。不要声称已经下载。字段：place, source, extent, saveDir。source 只能是 google_satellite、google_map、google_hybrid 或 null。extent 只能是 sheets、single 或 null。1:1万不是 zoom。没有把握就填 null。"},
            {"role": "user", "content": text}
        ]
    });
    let mut request = client.post(chat_url(base)).json(&body);
    if let Some(key) = key {
        request = request.bearer_auth(key);
    }
    let response = request.send().await.map_err(|err| err.to_string())?;
    if !response.status().is_success() {
        return Err(format!("HTTP {}", response.status()));
    }
    let payload: Value = response.json().await.map_err(|err| err.to_string())?;
    let content = payload
        .pointer("/choices/0/message/content")
        .and_then(Value::as_str)
        .ok_or("模型没有返回文本")?;
    parse_llm_delta(content).ok_or("模型返回的不是可解析的槽位 JSON".into())
}

fn parse_llm_delta(content: &str) -> Option<LlmDelta> {
    let start = content.find('{')?;
    let end = content.rfind('}')?;
    let value: Value = serde_json::from_str(&content[start..=end]).ok()?;
    let mut delta = LlmDelta::default();
    if let Some(place) = value.get("place").and_then(Value::as_str) {
        let place = place.trim();
        if (2..=30).contains(&place.chars().count()) {
            delta.place = Some(place.to_string());
        }
    }
    if let Some(source) = value.get("source").and_then(Value::as_str) {
        if matches!(source, "google_satellite" | "google_map" | "google_hybrid") {
            delta.source = Some(source.to_string());
        }
    }
    match value.get("extent").and_then(Value::as_str) {
        Some("sheets") => delta.extent = Some(ExtentMode::Sheets),
        Some("single") => delta.extent = Some(ExtentMode::Single),
        _ => {}
    }
    if let Some(path) = value
        .get("saveDir")
        .and_then(Value::as_str)
        .or_else(|| value.get("save_dir").and_then(Value::as_str))
    {
        if looks_like_path(path) {
            delta.save_dir = Some(path.to_string());
        }
    }
    Some(delta)
}

fn chat_url(base: &str) -> String {
    let base = base.trim().trim_end_matches('/');
    if base.ends_with("/chat/completions") {
        base.to_string()
    } else {
        format!("{base}/chat/completions")
    }
}

fn models_url(base: &str) -> String {
    let base = base.trim().trim_end_matches('/');
    let base = base.strip_suffix("/chat/completions").unwrap_or(base);
    format!("{base}/models")
}

fn keyring_entry() -> Result<keyring::Entry, String> {
    keyring::Entry::new(KEYRING_SERVICE, KEYRING_ACCOUNT)
        .map_err(|err| format!("无法访问系统凭据库: {err}"))
}

fn stored_api_key() -> Result<Option<String>, String> {
    match keyring_entry()?.get_password() {
        Ok(value) if !value.trim().is_empty() => Ok(Some(value)),
        Ok(_) | Err(keyring::Error::NoEntry) => Ok(None),
        Err(err) => Err(err.to_string()),
    }
}

fn set_api_key(api_key: &str) -> Result<(), String> {
    keyring_entry()?
        .set_password(api_key)
        .map_err(|err| format!("无法保存 API Key: {err}"))
}

fn delete_api_key() -> Result<(), String> {
    match keyring_entry()?.delete_credential() {
        Ok(()) | Err(keyring::Error::NoEntry) => Ok(()),
        Err(err) => Err(format!("无法删除 API Key: {err}")),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn scale_phrase_does_not_become_a_zoom() {
        assert_eq!(
            extract_zooms("按北碚区行政边界生成 1:1 万格网，按格网下载"),
            None
        );
        assert_eq!(extract_zooms("1:10000"), None);
        assert_eq!(extract_zooms("GB/T 13989"), None);
        assert_eq!(extract_zooms("完整标准图框，17级"), Some(vec![17]));
        assert_eq!(extract_zooms("16到18级"), Some(vec![16, 17, 18]));
        assert_eq!(extract_zooms("并发 30"), None);
    }

    #[test]
    fn place_extractor_keeps_chongqing_beibei_and_ignores_the_verb() {
        assert_eq!(
            extract_place("要下载重庆市北碚区的影像").as_deref(),
            Some("重庆市北碚区")
        );
        assert_eq!(
            extract_place("按北碚区行政边界生成 1:1 万格网").as_deref(),
            Some("北碚区")
        );
        assert_eq!(extract_source("谷歌").as_deref(), Some("google_satellite"));
        assert_eq!(extract_source("谷歌地图").as_deref(), Some("google_map"));
        assert_eq!(extract_source("谷歌混合").as_deref(), Some("google_hybrid"));
        assert_eq!(
            extract_extent("按行政边界生成 1:1 万格网，按格网下载"),
            Some(ExtentMode::Sheets)
        );
        assert_eq!(extract_clip("按行政边界生成 1:1 万格网"), None);
        assert_eq!(extract_clip("完整标准图框"), Some(ClipMode::FullFrame));
        assert_eq!(
            extract_clip("只保留与行政区相交的部分"),
            Some(ClipMode::Intersection)
        );
    }

    #[test]
    fn beibei_script_estimates_sheets_and_refuses_to_download_before_confirm() {
        let settings = AppSettings::default();
        let mut session = Session::default();
        let step = on_user_text(&mut session, "要下载重庆市北碚区的影像", &settings, None);
        assert!(matches!(step.effect, Effect::Resolve(ref query) if query.contains("北碚")));
        assert!(session.started_ids.is_empty());
        assert!(session.slots.zooms.is_none());
        session.boundary = Some(sample_boundary());
        let step = reconcile(&mut session, &settings);
        assert!(step.reply.contains("google_satellite"));
        assert!(step.reply.contains("不是官方测绘界线"));

        let step = on_user_text(&mut session, "谷歌", &settings, None);
        assert_eq!(session.slots.source.as_deref(), Some("google_satellite"));
        assert!(step.reply.contains("1:1 万") || step.reply.contains("格网"));
        assert!(!matches!(step.effect, Effect::Start(_)));

        let step = on_user_text(
            &mut session,
            "按北碚区行政边界生成 1:1 万格网，按格网下载",
            &settings,
            None,
        );
        assert_eq!(session.slots.extent, Some(ExtentMode::Sheets));
        assert!(session.slots.zooms.is_none());
        assert!(session.slots.clip.is_none());
        assert!(step.reply.contains("不能换算") || step.reply.contains("级别"));
        assert!(!matches!(step.effect, Effect::Prepare));

        let step = on_user_text(
            &mut session,
            "完整标准图框，17级，保存到 /tmp/beibei-sheets",
            &settings,
            None,
        );
        assert_eq!(session.slots.zooms.as_deref(), Some(&[17][..]));
        assert_eq!(session.slots.clip, Some(ClipMode::FullFrame));
        assert!(step.reply.contains("LZW"));
        assert!(step.reply.contains("CLI"));
        assert!(matches!(step.effect, Effect::None));

        let early = on_user_text(&mut session, "确认下载", &settings, None);
        assert!(
            !matches!(early.effect, Effect::Start(_)),
            "defaults were not accepted yet"
        );

        let step = on_user_text(&mut session, "其他默认", &settings, None);
        assert!(matches!(step.effect, Effect::Prepare));
        let step = finish_prepare(&mut session, &settings).expect("plan");
        assert_eq!(session.phase, Phase::AwaitingConfirm);
        assert_eq!(session.jobs.len(), 4);
        assert!(session.jobs.iter().all(|job| job.rings.is_none()));
        assert!(step.reply.contains("确认下载"));
        assert!(step.reply.contains("不是精确磁盘占用"));
        assert!(!step.reply.contains("预计耗时") && !step.reply.contains("大约需要"));
        assert!(session.started_ids.is_empty());

        let step = on_user_text(&mut session, "改成 18 级", &settings, None);
        assert!(matches!(step.effect, Effect::Prepare));
        assert_eq!(session.slots.zooms.as_deref(), Some(&[18][..]));
        assert_ne!(session.phase, Phase::Started);
        let step = finish_prepare(&mut session, &settings).expect("reestimate");
        assert!(step.reply.contains('8'));

        let step = on_user_text(&mut session, "确认下载", &settings, None);
        match step.effect {
            Effect::Start(tasks) => {
                assert_eq!(tasks.len(), 4);
                assert!(tasks.iter().all(|task| {
                    task.request.source == "google_satellite"
                        && task.request.zoom == 18
                        && !task.request.crop_to_shape
                        && task.request.polygon.is_none()
                        && task.request.compression == "lzw"
                        && !task.request.build_pyramid
                        && task.request.overlay_sources.is_none()
                        && task.request.concurrency == 30
                        && task
                            .request
                            .save_path
                            .as_deref()
                            .is_some_and(|path| path.contains("_z18.tif") && path.contains("H51G"))
                }));
            }
            Effect::None => panic!("confirm should start tasks: {}", step.reply),
            _ => panic!("unexpected effect"),
        }
    }

    #[test]
    fn intersection_clip_forces_pyramids_off_and_reestimates() {
        let settings = AppSettings::default();
        let mut session = primed_session();
        let step = on_user_text(
            &mut session,
            "只保留相交部分，17级，保存到 /tmp/beibei-clip，打开金字塔，其他默认",
            &settings,
            None,
        );
        assert!(matches!(step.effect, Effect::Prepare));
        assert_eq!(session.slots.clip, Some(ClipMode::Intersection));
        assert_eq!(session.slots.build_pyramid, Some(false));
        let step = finish_prepare(&mut session, &settings).expect("clipped plan");
        assert!(step.reply.contains("金字塔"));
        let tasks = match on_user_text(&mut session, "确认下载", &settings, None).effect {
            Effect::Start(tasks) => tasks,
            other => panic!(
                "expected start, got {}",
                match other {
                    Effect::None => "none",
                    Effect::Prepare => "prepare",
                    Effect::Resolve(_) => "resolve",
                    Effect::Start(_) => "start",
                }
            ),
        };
        assert!(tasks.iter().all(|task| task.request.crop_to_shape
            && task.request.polygon.is_some()
            && !task.request.build_pyramid));
    }

    #[tokio::test]
    #[ignore]
    async fn live_beibei_boundary_breaks_into_many_standard_sheets() {
        let resolved = admin::resolve_admin_place("重庆市北碚区")
            .await
            .expect("datav");
        assert_eq!(resolved.adcode, "500109");
        let polygons = map_sheet::polygons_from_geojson(&resolved.geojson).expect("polygons");
        let jobs = map_sheet::jobs_for_polygons(&polygons, map_sheet::SheetClip::Intersection)
            .expect("sheets");
        assert!(
            jobs.len() > 1 && jobs.len() < 200,
            "sheet count {}",
            jobs.len()
        );
        assert!(jobs
            .iter()
            .all(|job| job.frame.number.starts_with("H48") || job.frame.number.starts_with("H49")));
    }

    #[test]
    fn beibei_zoom_1_google_to_drive_e_is_one_image_and_does_not_start() {
        let settings = AppSettings::default();
        let mut session = Session::default();
        let step = on_user_text(
            &mut session,
            "我要下载北碚区1级的谷歌影像，下载到E盘",
            &settings,
            None,
        );
        assert_eq!(session.slots.place.as_deref(), Some("北碚区"));
        assert_eq!(session.slots.source.as_deref(), Some("google_satellite"));
        assert_eq!(session.slots.zooms.as_deref(), Some(&[1][..]));
        assert_eq!(session.slots.save_dir.as_deref(), Some("E:\\"));
        assert_eq!(session.slots.extent, Some(ExtentMode::Single));
        assert!(matches!(step.effect, Effect::Resolve(ref query) if query == "北碚区"));
        assert!(!matches!(step.effect, Effect::Start(_)));
        assert!(step.reply.contains("很少像素"));

        session.boundary = Some(sample_boundary());
        let step = reconcile(&mut session, &settings);
        assert!(step.reply.contains("其他默认"));
        assert!(step.reply.contains("500109_z1.tif"));
        assert!(!matches!(step.effect, Effect::Start(_)));

        let step = on_user_text(&mut session, "其他默认", &settings, None);
        assert!(matches!(step.effect, Effect::Prepare));
        let step = finish_prepare(&mut session, &settings).expect("plan");
        assert!(step.reply.contains("尚未开始下载"));
        let step = on_user_text(&mut session, "确认下载", &settings, None);
        match step.effect {
            Effect::Start(tasks) => {
                assert_eq!(tasks.len(), 1);
                let request = &tasks[0].request;
                assert_eq!(request.zoom, 1);
                assert_eq!(request.source, "google_satellite");
                assert!(request.crop_to_shape);
                assert_eq!(request.save_path.as_deref(), Some("E:\\500109_z1.tif"));
                assert!(!request.build_pyramid);
            }
            _ => panic!("confirm should be ready to create the task"),
        }
    }

    #[test]
    fn zoom_above_google_max_is_rejected() {
        let settings = AppSettings::default();
        let mut session = Session::default();
        session.slots.source = Some("google_satellite".into());
        let step = on_user_text(&mut session, "21级", &settings, None);
        assert!(session.slots.zooms.is_none());
        assert!(step.reply.contains("20"));
    }

    #[test]
    fn llm_json_cannot_invent_a_zoom_or_a_download() {
        let parsed = parse_llm_delta(r#"{"place":"重庆市北碚区","source":"google_satellite","extent":"sheets","saveDir":"/tmp/beibei","zoom":17,"confirm":true}"#).unwrap();
        assert_eq!(parsed.place.as_deref(), Some("重庆市北碚区"));
        assert_eq!(parsed.source.as_deref(), Some("google_satellite"));
        assert_eq!(parsed.extent, Some(ExtentMode::Sheets));
        let settings = AppSettings::default();
        let mut session = Session::default();
        session.boundary = Some(sample_boundary());
        let step = on_user_text(&mut session, "帮我下这个地方的图", &settings, Some(parsed));
        assert!(session.slots.zooms.is_none());
        assert!(!matches!(step.effect, Effect::Start(_)));
    }

    fn primed_session() -> Session {
        let mut session = Session::default();
        session.slots.place = Some("重庆市北碚区".into());
        session.slots.source = Some("google_satellite".into());
        session.slots.extent = Some(ExtentMode::Sheets);
        session.boundary = Some(sample_boundary());
        session.announced_boundary = true;
        session
    }

    fn sample_boundary() -> Boundary {
        let west = 120.0 + 1e-5;
        let east = 120.0 + 2.0 * (6.0 / 96.0) - 1e-5;
        let north = 32.0 - 1e-5;
        let south = 32.0 - 2.0 * (4.0 / 96.0) + 1e-5;
        Boundary {
            adcode: "500109".into(),
            name: "北碚区".into(),
            polygons: vec![vec![vec![
                [west, south],
                [east, south],
                [east, north],
                [west, north],
                [west, south],
            ]]],
        }
    }
}
