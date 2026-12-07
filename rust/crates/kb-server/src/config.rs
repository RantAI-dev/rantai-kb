//! Typed configuration reading environment variables at startup.

use std::time::Duration;

use anyhow::{Result, bail};
use kb_engine::{EngineSettings, IngestSettings};
use kb_extract::ExtractConfig;
use kb_inference::{ExpansionSettings, ExtractorSettings};
use kb_store_blob::S3Settings;
use kb_store_pg::PgSettings;
use serde::{Deserialize, Serialize};

/// Which [`kb_ports::EntityExtractor`] ingest uses (`KB_ENTITY_EXTRACTOR`).
///
/// The default is `llm`, which is what production ran before the graph arm
/// existed and is therefore the compatible choice. `heuristic` is the free local
/// one: no key, no network, no spend (AGENTS rule 7), which is what makes the
/// graph arm measurable at all — an arm you can only measure by paying for it
/// gets measured once.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Default)]
pub enum EntityExtractorChoice {
    #[default]
    Llm,
    Heuristic,
}

/// Which [`kb_ports::GraphStore`] the entity graph is written to
/// (`KB_GRAPH_STORE`).
///
/// Unset means none, and that is the default: with no graph store there is no
/// graph, and the graph arm has nothing to walk. The Postgres adapter shares the
/// pool the rest of the process already holds.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Default)]
pub enum GraphStoreChoice {
    #[default]
    None,
    Pg,
}

/// Graph retrieval arm tunables (`KB_GRAPH_ARM`, `KB_GRAPH_*`).
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct GraphArmSettings {
    /// Master switch. Off by default: §11 says graph RAG loses on fact lookup,
    /// and an arm that is on before it has been measured is an arm that has not.
    pub enabled: bool,
    /// Entities seeded into personalised PageRank, from `match_entities`.
    pub max_seeds: usize,
    /// PPR `eps`. The push solver's termination tolerance.
    pub tolerance: f32,
    /// PPR restart probability.
    pub damping: f32,
    /// Cached scoped graphs, and the byte budget across them.
    pub cache_entries: usize,
    pub cache_bytes: usize,
    /// Graph-ranked chunks fetched before fusion.
    pub candidates: usize,
}

impl Default for GraphArmSettings {
    fn default() -> Self {
        Self {
            enabled: false,
            max_seeds: 8,
            tolerance: 1e-3,
            damping: 0.85,
            cache_entries: 16,
            cache_bytes: 256 * 1024 * 1024,
            candidates: 20,
        }
    }
}

/// Global (graph community) arm tunables (`KB_GLOBAL_ARM`, `KB_GLOBAL_ARM_*`).
///
/// `DEC-5` built this arm although `EVAL-3` measured a loss, so it is off by
/// default and every setting here is inert until an operator turns it on.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct GlobalArmSettings {
    /// Master switch. Off by default.
    pub enabled: bool,
    /// Communities selected per aggregative query.
    pub communities: usize,
    /// RRF weight of the arm's chunk list.
    pub weight: f32,
    /// Chunks the arm may contribute per query.
    pub chunks: usize,
}

impl Default for GlobalArmSettings {
    fn default() -> Self {
        Self {
            enabled: false,
            communities: 3,
            weight: 0.5,
            chunks: 200,
        }
    }
}

#[derive(Clone, Debug)]
pub struct Config {
    pub bind_addr: String,
    pub pg: PgSettings,
    pub qdrant: kb_store_qdrant::QdrantSettings,
    pub qdrant_collection_override: Option<String>,
    pub s3: S3Settings,
    pub embedder: EmbedderConfig,
    pub reranker: RerankerConfig,
    pub expansion: ExpansionSettings,
    pub engine: EngineSettings,
    pub extract: ExtractConfig,
    /// LLM entity/relation extraction settings (`ENTITY_EXTRACTION_*`).
    pub entity: ExtractorSettings,
    /// Which extractor ingest uses (`KB_ENTITY_EXTRACTOR`).
    pub entity_extractor: EntityExtractorChoice,
    /// Which graph store ingest writes the entity graph to (`KB_GRAPH_STORE`).
    pub graph_store: GraphStoreChoice,
    /// Whether the graph retrieval arm runs (`KB_GRAPH_ARM`).
    pub graph_arm: GraphArmSettings,
    /// The tree arm's tunables (`KB_TREE_ARM`, DEC-4). `None` turns it off,
    /// which is the default and leaves the pipeline unchanged.
    pub tree_arm: Option<kb_engine::TreeArmConfig>,
    /// The global (graph community) arm (`KB_GLOBAL_ARM`, `DEC-5`).
    pub global_arm: GlobalArmSettings,
    /// In-process ingest worker: whether it runs, and how it is tuned.
    pub worker: WorkerConfig,
    /// Reported by `GET /health` (`KB_VERSION`).
    pub version: String,
    pub request_timeout: Duration,
    /// Content-addressed disk cache for embeddings and extraction
    /// (`KB_CACHE_DIR`). `None` turns caching off.
    pub cache: Option<CacheConfig>,
    /// The page-image arm (`KB_PAGE_EMBEDDING_MODEL`). `None` turns it off.
    pub pages: Option<PageArmSettings>,
    /// The visual stage of ingest (`KB_IMAGES`, `KB_IMAGE_*`, `ING-5`).
    pub visuals: VisualConfig,
    /// The table store (`TBL-1`): grids as Parquet, typed queries in DuckDB.
    pub tables: TablesConfig,
    /// The deployment tier preset that shaped this config (`KB_TIER`), with
    /// the variables it filled. `None` when no tier is set.
    pub tier: Option<crate::tier::TierPlan>,
    /// What the upload route does with a file the tenant already has
    /// (`KB_UPLOAD_DEDUPE`). `reject` by default.
    pub upload_dedupe: kb_core::policy::UploadDedupe,
    /// Whether the thin Streamable-HTTP MCP endpoint is mounted (`KB_MCP`).
    /// Off by default: when off, `/mcp` is just an unknown path.
    pub mcp_enabled: bool,
    /// Confidence bands fitted per scoring model (`RET-18`). Loaded from
    /// `KB_CONFIDENCE_CALIBRATION` at startup; a bad file is a startup error.
    /// Empty by default, so every answer is honestly `calibrated: false`.
    pub confidence_table: kb_core::CalibrationTable,
}

/// The table store (`TBL-1`). On by default: a document with no tables is
/// unchanged, and a document with one becomes answerable rather than just
/// searchable.
#[derive(Clone, Debug)]
pub struct TablesConfig {
    /// `KB_TABLES=false` turns grid storage and the table routes off. Ingest
    /// then stores no grids and indexes no table units; `/v1/tables` 404s.
    pub enabled: bool,
    /// Where downloaded Parquet grids are cached, one file per grid version.
    pub cache_dir: std::path::PathBuf,
    /// `KB_TABLE_QUERY_TIMEOUT_MS` (`QUERY_TIMEOUT_MS` by default).
    pub query_timeout_ms: u64,
}

impl Default for TablesConfig {
    fn default() -> Self {
        Self {
            enabled: true,
            cache_dir: std::env::temp_dir().join("rantai-kb-tables"),
            query_timeout_ms: kb_core::tables::QUERY_TIMEOUT_MS,
        }
    }
}

/// The visual stage (`ING-5`): every picture in a document read by what it
/// shows. On by default (`KB_IMAGES`): without an image describer it still
/// indexes pictures that carry alt text or a caption; with one
/// (`KB_IMAGE_DESCRIBE_MODEL`), every picture.
#[derive(Clone, Debug)]
pub struct VisualConfig {
    pub enabled: bool,
    pub describer: Option<kb_inference::ImageDescriberSettings>,
    pub settings: kb_engine::visuals::VisualSettings,
}

/// The default image-describer endpoint: OpenRouter's chat completions.
pub const DEFAULT_IMAGE_DESCRIBE_BASE_URL: &str = "https://openrouter.ai/api/v1/chat/completions";

fn visual_config<F>(lookup: &F) -> Result<VisualConfig>
where
    F: Fn(&str) -> Option<String>,
{
    let enabled = bool_flag(lookup, "KB_IMAGES", true);
    let describer = match lookup("KB_IMAGE_DESCRIBE_MODEL")
        .map(|v| v.trim().to_string())
        .filter(|v| !v.is_empty())
    {
        None => None,
        Some(model) => {
            let base_url = lookup("KB_IMAGE_DESCRIBE_BASE_URL")
                .map(|v| v.trim().to_string())
                .filter(|v| !v.is_empty())
                .unwrap_or_else(|| DEFAULT_IMAGE_DESCRIBE_BASE_URL.to_string());
            // The OpenRouter key is only a fallback for OpenRouter itself: a
            // local server must never be sent it.
            let api_key = lookup("KB_IMAGE_DESCRIBE_API_KEY")
                .filter(|s| !s.trim().is_empty())
                .or_else(|| {
                    if base_url.contains("openrouter.ai") {
                        lookup("OPENROUTER_API_KEY").filter(|s| !s.trim().is_empty())
                    } else {
                        None
                    }
                });
            Some(kb_inference::ImageDescriberSettings {
                base_url,
                model,
                api_key,
                request_timeout: Duration::from_millis(
                    int_var(lookup, "KB_IMAGE_DESCRIBE_TIMEOUT_MS", 120_000u64)?.max(1_000),
                ),
                max_tokens: int_var(lookup, "KB_IMAGE_DESCRIBE_MAX_TOKENS", 400u32)?.max(32),
                no_reasoning: bool_flag(lookup, "KB_IMAGE_DESCRIBE_NO_REASONING", false),
                language: lookup("KB_IMAGE_DESCRIBE_LANGUAGE")
                    .map(|v| v.trim().to_string())
                    .filter(|v| !v.is_empty())
                    .unwrap_or_else(|| "English".to_string()),
                max_attempts: int_var(lookup, "KB_IMAGE_DESCRIBE_ATTEMPTS", 4u32)?.clamp(1, 10),
            })
        }
    };
    let defaults = kb_engine::visuals::VisualSettings::default();
    let rules = kb_core::visuals::SelectRules {
        min_side: int_var(lookup, "KB_IMAGE_MIN_SIDE", defaults.rules.min_side)?,
        min_area: int_var(lookup, "KB_IMAGE_MIN_AREA", defaults.rules.min_area)?,
        max_aspect: match lookup("KB_IMAGE_MAX_ASPECT").map(|v| v.trim().to_string()) {
            Some(v) if !v.is_empty() => {
                v.parse::<f32>().ok().filter(|a| *a >= 1.0).ok_or_else(|| {
                    anyhow::anyhow!("KB_IMAGE_MAX_ASPECT must be a number >= 1, got {v:?}")
                })?
            }
            _ => defaults.rules.max_aspect,
        },
        repeat_ornament: int_var(
            lookup,
            "KB_IMAGE_REPEAT_ORNAMENT",
            defaults.rules.repeat_ornament,
        )?,
        max_per_document: int_var(
            lookup,
            "KB_IMAGE_MAX_PER_DOCUMENT",
            defaults.rules.max_per_document,
        )?,
    };
    let describe_timeout = describer.as_ref().map_or(defaults.describe_timeout, |d| {
        d.request_timeout * d.max_attempts.max(1)
    });
    let settings = kb_engine::visuals::VisualSettings {
        rules,
        describe_concurrency: int_var(lookup, "KB_IMAGE_DESCRIBE_CONCURRENCY", 2usize)?
            .clamp(1, 32),
        describe_timeout,
        pdf_images: bool_flag(lookup, "KB_IMAGE_PDF", false),
        context_chars: int_var(lookup, "KB_IMAGE_CONTEXT_CHARS", defaults.context_chars)?,
    };
    if enabled {
        match &describer {
            Some(d) => tracing::info!(model = %d.model, url = %d.base_url, "image describing on"),
            None => tracing::info!(
                "images: no describer (KB_IMAGE_DESCRIBE_MODEL unset); pictures are indexed by alt text and captions only"
            ),
        }
    }
    Ok(VisualConfig {
        enabled,
        describer,
        settings,
    })
}

/// Page-image arm wiring: which multimodal embedder, how pages are rendered,
/// and how the arm is fused (`docs/eval-ab/vidore3-hr-en-image`).
#[derive(Clone, Debug)]
pub struct PageArmSettings {
    pub embedder: kb_inference::PageEmbedderSettings,
    pub dpi: u32,
    pub max_pages: u32,
    /// Characters of each page's text embedded with its image
    /// (`KB_PAGE_TEXT_CHARS`, default 6000; 0 = image only).
    pub text_chars: usize,
    pub arm: kb_engine::PageArmConfig,
    /// The opt-in live vision rerank of the top page images
    /// (`KB_PAGE_VISION_RERANK_MODEL`). `None` leaves it off.
    pub vision: Option<PageVisionSettings>,
    /// Opt-in visual description of each page at ingest
    /// (`KB_PAGE_CAPTION_MODEL`). `None` leaves it off.
    pub caption: Option<PageCaptionSettings>,
}

/// Live vision rerank wiring: which vision model scores the page images, and
/// how its order is blended with the current one.
#[derive(Clone, Debug)]
pub struct PageVisionSettings {
    pub scorer: kb_inference::VisionScorerSettings,
    pub config: kb_engine::PageVisionRerankConfig,
}

/// Ingest-time page captions (`KB_PAGE_CAPTION_MODEL`). Opt-in, and only with
/// the page arm: without rendered pages there is nothing to describe.
#[derive(Clone, Debug)]
pub struct PageCaptionSettings {
    pub describer: kb_inference::PageDescriberSettings,
    pub config: kb_engine::PageCaptionConfig,
}

/// Where the disk caches live and how their keys are scoped.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CacheConfig {
    pub dir: std::path::PathBuf,
    /// Extra text folded into the embedding fingerprint
    /// (`KB_EMBEDDING_CACHE_TAG`), for when the same model name is served at a
    /// different quantisation and its vectors must not be mixed.
    pub embedding_tag: String,
}

/// Ingest worker wiring and tunables, ported from `src/lib/ingest/worker.ts`.
///
/// The `Math.max` floors there are part of the contract, not cosmetics: they
/// stop a mistyped `0` from turning the worker into a busy loop or from
/// reclaiming jobs that are merely slow.
#[derive(Clone, Debug)]
pub struct WorkerConfig {
    /// `KB_WORKER_ENABLED=false` serves the API without running the worker.
    pub enabled: bool,
    /// Jobs in flight at once (`KB_JOB_WORKERS`, default 6; floor 1).
    /// `KB_INGEST_CONCURRENCY` is accepted as an alias.
    pub job_workers: usize,
    /// How many jobs may be in each stage of the pipeline at once
    /// (`KB_SEATS`).
    pub seats: kb_engine::SeatCapacity,
    /// Claim poll interval (`KB_INGEST_POLL_MS`, floor 500).
    pub poll_ms: u64,
    /// "processing" staleness cutoff (`KB_INGEST_STALE_MS`, floor 60_000).
    pub stale_ms: u64,
    /// Attempts before a stranded job fails (`KB_INGEST_MAX_ATTEMPTS`, floor 1).
    pub max_attempts: i32,
    /// Stale-reclaim sweep interval (`KB_INGEST_RECLAIM_MS`, floor 15_000).
    pub reclaim_ms: u64,
    /// Age before a failed job's stored file is reaped (`KB_INGEST_REAP_DAYS`).
    pub reap_days: u32,
    /// Reaper sweep interval (`KB_INGEST_REAP_MS`).
    pub reap_ms: u64,
    /// Strip running headers, footers and page numbers before chunking
    /// (`KB_STRIP_PAGE_FURNITURE`).
    pub strip_page_furniture: bool,
    /// Run entity and relation extraction at all
    /// (`KB_ENTITY_EXTRACTION_ENABLED`, default on).
    pub entity_extraction_enabled: bool,
    /// Characters of each chunk sent to the embedder, 0 = all
    /// (`KB_EMBEDDING_MAX_CHARS`).
    pub embedding_max_chars: usize,
    /// Fill each chunk's `contextualPrefix` from the document's outline and
    /// include it in the embedded and BM25 text
    /// (`KB_CONTEXTUAL_HEADERS`, default on).
    pub contextual_headers: bool,
    /// Chunk size and overlap in characters (`KB_CHUNK_SIZE`, default 800;
    /// `KB_CHUNK_OVERLAP`, default 200). Changing them changes chunk boundaries,
    /// so a corpus is re-chunked only on re-ingest.
    pub chunk_size: u32,
    pub chunk_overlap: u32,
    /// The extraction quality gate (`KB_EXTRACT_QUALITY_GATE`), when it is on
    /// (`#29`).
    ///
    /// `None` means the gate does not run: every document keeps the
    /// behaviour it always had, and the numbers are still recorded.
    pub quality: Option<kb_core::quality::QualityOptions>,
    /// How long a job waits before it tries an unavailable backend again
    /// (`KB_OCR_WAIT_BACKOFF_S`, default 30 s).
    pub ocr_wait_backoff_s: u64,
    /// The longest a job waits between two tries (`KB_OCR_WAIT_MAX_S`,
    /// default 600 s).
    pub ocr_wait_max_s: u64,
    /// How many times a job may wait for an unavailable backend before it
    /// fails for good (`KB_OCR_WAIT_MAX_ATTEMPTS`, default 10).
    pub ocr_wait_max_attempts: u32,
}

impl WorkerConfig {
    /// Engine settings for the worker these values describe.
    #[must_use]
    pub fn ingest_settings(&self) -> IngestSettings {
        IngestSettings {
            job_workers: self.job_workers,
            poll_interval: Duration::from_millis(self.poll_ms),
            stale_after: Duration::from_millis(self.stale_ms),
            max_attempts: self.max_attempts,
            reclaim_interval: Duration::from_millis(self.reclaim_ms),
            strip_page_furniture: self.strip_page_furniture,
            entity_extraction_enabled: self.entity_extraction_enabled,
            embedding_max_chars: self.embedding_max_chars,
            contextual_headers: self.contextual_headers,
            seats: self.seats,
            chunking: kb_core::chunk::SmartChunkingOptions {
                max_chunk_size: Some(self.chunk_size),
                overlap_size: Some(self.chunk_overlap),
                ..kb_engine::INGEST_CHUNKING
            },
            quality: self.quality,
            // The wait for an unavailable backend (`#36`). Bounded on both
            // ends: the wait grows with the attempt count, and a job that
            // keeps waiting eventually fails instead of waiting forever.
            ocr_wait_backoff: Duration::from_secs(self.ocr_wait_backoff_s),
            ocr_wait_max_backoff: Duration::from_secs(self.ocr_wait_max_s),
            ocr_wait_max_attempts: self.ocr_wait_max_attempts,
            ..IngestSettings::default()
        }
    }
}

/// Read the seat capacities from `KB_SEATS="extract=2,embed=4,store=2"`.
///
/// An unknown stage name or a count of `0` is a startup error, not a silent
/// fallback: a stage with no seats never runs, and a mistyped stage name
/// would leave the operator believing a limit is in place that is not.
pub(crate) fn read_seats<F>(lookup: &F) -> Result<kb_engine::SeatCapacity>
where
    F: Fn(&str) -> Option<String>,
{
    let mut capacity = kb_engine::SeatCapacity::default();
    let Some(raw) = lookup("KB_SEATS")
        .map(|v| v.trim().to_string())
        .filter(|v| !v.is_empty())
    else {
        return Ok(capacity);
    };
    for entry in raw.split(',') {
        let entry = entry.trim();
        if entry.is_empty() {
            continue;
        }
        let Some((name, count)) = entry.split_once('=') else {
            bail!("KB_SEATS entry {entry:?} must be name=count (extract=2,embed=4,store=2)");
        };
        let name = name.trim().to_ascii_lowercase();
        let count: usize = count.trim().parse().map_err(|_| {
            anyhow::anyhow!("KB_SEATS {name} must be a whole number, got {count:?}")
        })?;
        if count == 0 {
            bail!("KB_SEATS {name} must be at least 1: a stage with no seats never runs");
        }
        match name.as_str() {
            "extract" => capacity.extract = count,
            "embed" => capacity.embed = count,
            "store" => capacity.store = count,
            other => {
                bail!("KB_SEATS has no stage {other:?}: the stages are extract, embed and store")
            }
        }
    }
    Ok(capacity)
}

fn read_worker<F>(
    lookup: &F,
    quality: Option<kb_core::quality::QualityOptions>,
) -> Result<WorkerConfig>
where
    F: Fn(&str) -> Option<String>,
{
    // `KB_JOB_WORKERS` is the name; `KB_INGEST_CONCURRENCY` stays accepted as
    // an alias so an existing deployment keeps working. When both are set the
    // new name wins.
    let job_workers = if lookup("KB_JOB_WORKERS").is_some() {
        int_var(lookup, "KB_JOB_WORKERS", kb_engine::DEFAULT_JOB_WORKERS)?
    } else {
        int_var(
            lookup,
            "KB_INGEST_CONCURRENCY",
            kb_engine::DEFAULT_JOB_WORKERS,
        )?
    };
    Ok(WorkerConfig {
        enabled: lookup("KB_WORKER_ENABLED").as_deref() != Some("false"),
        // `Math.max(floor, parseInt(value, 10))` in the TypeScript worker: a
        // missing or unparsable value takes the documented default, and a
        // value below the floor is raised to it.
        job_workers: job_workers.max(1) as usize,
        seats: read_seats(lookup)?,
        poll_ms: int_var(lookup, "KB_INGEST_POLL_MS", 3000)
            .unwrap_or(3000)
            .max(500),
        stale_ms: int_var(lookup, "KB_INGEST_STALE_MS", 300_000)
            .unwrap_or(300_000)
            .max(60_000),
        max_attempts: int_var(lookup, "KB_INGEST_MAX_ATTEMPTS", 3)
            .unwrap_or(3)
            .max(1),
        reclaim_ms: int_var(lookup, "KB_INGEST_RECLAIM_MS", 60_000)
            .unwrap_or(60_000)
            .max(15_000),
        reap_days: int_var(lookup, "KB_INGEST_REAP_DAYS", 7)
            .unwrap_or(7)
            .max(0) as u32,
        reap_ms: int_var(lookup, "KB_INGEST_REAP_MS", 3_600_000)
            .unwrap_or(3_600_000)
            .max(1000),
        strip_page_furniture: bool_flag(lookup, "KB_STRIP_PAGE_FURNITURE", false),
        entity_extraction_enabled: bool_flag(lookup, "KB_ENTITY_EXTRACTION_ENABLED", true),
        embedding_max_chars: int_var(lookup, "KB_EMBEDDING_MAX_CHARS", 0usize).unwrap_or(0),
        contextual_headers: bool_flag(lookup, "KB_CONTEXTUAL_HEADERS", true),
        chunk_size: int_var(lookup, "KB_CHUNK_SIZE", 800u32)
            .unwrap_or(800)
            .max(100),
        chunk_overlap: int_var(lookup, "KB_CHUNK_OVERLAP", 200u32).unwrap_or(200),
        quality,
        // How long a job waits for a backend that is not there (`#36`).
        // The floor is one second: a zero wait is a hot loop.
        ocr_wait_backoff_s: int_var(lookup, "KB_OCR_WAIT_BACKOFF_S", 30u64)
            .unwrap_or(30)
            .max(1),
        ocr_wait_max_s: int_var(lookup, "KB_OCR_WAIT_MAX_S", 600u64)
            .unwrap_or(600)
            .max(1),
        ocr_wait_max_attempts: int_var(lookup, "KB_OCR_WAIT_MAX_ATTEMPTS", 10u32)
            .unwrap_or(10)
            .max(1),
    })
}

#[derive(Clone, Debug)]
pub struct EmbedderConfig {
    pub base_url: String,
    pub model: String,
    pub api_key: Option<String>,
    pub dimension: u32,
    pub batch_size: u32,
    pub embed_concurrency: u32,
    pub query_prefix: String,
    pub passage_prefix: String,
    /// `KB_EMBEDDING_INPUT_TYPE=true`: send Voyage's `input_type`
    /// (`query` / `document`) with every embedding request.
    pub send_input_type: bool,
    /// `KB_EMBEDDING_FORMAT`: `openai` (default, `/v1/embeddings`) or
    /// `omniembed` (vLLM `/v2/embed`, the shape an OmniEmbed-style multimodal
    /// model needs so one endpoint serves text and pages in one space).
    pub format: kb_inference::EmbedFormat,
    pub request_timeout: Duration,
}

impl EmbedderConfig {
    /// What a cached vector depends on besides its text and prefix: the model
    /// and its dimension. Not the URL: the same model served from another host
    /// yields the same vectors. A different quantisation behind the same model
    /// name is what `KB_EMBEDDING_CACHE_TAG` is for. The query and passage
    /// prefixes are keyed per side by `kb_cache::CachedEmbedder::with_prefixes`.
    #[must_use]
    pub fn cache_fingerprint(&self, tag: &str) -> String {
        // `input_type` changes the vector, so it is part of the key; the
        // suffix is omitted when off so existing cache entries stay valid.
        let input_type = if self.send_input_type {
            "|input_type=1"
        } else {
            ""
        };
        format!(
            "model={}|dim={}{input_type}|tag={tag}",
            self.model, self.dimension
        )
    }

    /// The prefixes the inner embedder really applies. With an out-of-band
    /// instruction (`input_type`, or every OmniEmbed request) the text is not
    /// prefixed, so the cache key must not claim a prefix either (`ING-9`).
    #[must_use]
    pub fn effective_prefixes(&self) -> (&str, &str) {
        if self.send_input_type || self.format == kb_inference::EmbedFormat::OmniEmbed {
            ("", "")
        } else {
            (&self.query_prefix, &self.passage_prefix)
        }
    }
}

#[derive(Clone, Debug)]
pub enum RerankerConfig {
    Disabled,
    /// LLM-as-reranker over OpenRouter. Also the TS default for unset or
    /// unknown `KB_RERANK_PROVIDER`.
    Llm {
        model: String,
        api_key: String,
    },
    Tei {
        base_url: String,
        model: String,
    },
    Vllm {
        base_url: String,
        model: String,
    },
    Cohere {
        model: String,
        api_key: String,
        endpoint: Option<String>,
    },
}

impl Config {
    /// A required variable, or an error that names the one that is missing.
    pub fn required_var<F>(lookup: &F, name: &str) -> Result<String>
    where
        F: Fn(&str) -> Option<String>,
    {
        match lookup(name) {
            Some(val) if !val.trim().is_empty() => Ok(val),
            _ => bail!("missing required environment variable: {name}"),
        }
    }

    /// Postgres settings from the environment.
    ///
    /// Read separately from [`Config::from_lookup`] because the CLI needs a
    /// database without an inference provider: `create-api-key` and `migrate`
    /// never embed anything, and forcing `OPENROUTER_API_KEY` on an operator's
    /// migration shell would be a barrier with no upside.
    ///
    /// # Errors
    ///
    /// Fails when `DATABASE_URL` is unset or blank.
    pub fn pg_from_lookup<F>(lookup: F) -> Result<PgSettings>
    where
        F: Fn(&str) -> Option<String>,
    {
        Ok(PgSettings {
            database_url: Self::required_var(&lookup, "DATABASE_URL")?,
            max_connections: 10,
            connect_timeout: Duration::from_secs(5),
            acquire_timeout: Duration::from_secs(5),
        })
    }

    /// Qdrant settings from the environment, and the collection override.
    ///
    /// Read separately from [`Config::from_lookup`] so `apply-schema` can create
    /// the collections without an inference provider: a Qdrant collection needs
    /// the model slug and the width, not an API key.
    ///
    /// # Errors
    ///
    /// Fails when `KB_QDRANT_QUANTIZATION` is not one of `off|scalar|binary`,
    /// or when `KB_QDRANT_QUANT_RESCORE` is not a boolean: a setting that
    /// cannot be honoured must stop startup rather than silently index float32.
    pub fn qdrant_from_lookup<F>(
        lookup: &F,
        model_slug: &str,
    ) -> Result<(kb_store_qdrant::QdrantSettings, Option<String>)>
    where
        F: Fn(&str) -> Option<String>,
    {
        let url = lookup("QDRANT_GRPC_URL")
            .or_else(|| lookup("QDRANT_URL"))
            .unwrap_or_else(|| "http://127.0.0.1:16334".to_string());
        let api_key = lookup("QDRANT_API_KEY").filter(|s| !s.trim().is_empty());
        let collection_override = lookup("QDRANT_COLLECTION").filter(|s| !s.trim().is_empty());
        let (quantization, quant_oversampling, quant_rescore) =
            kb_store_qdrant::quantization_from_env(lookup).map_err(anyhow::Error::msg)?;
        let settings = kb_store_qdrant::QdrantSettings {
            url,
            api_key,
            model_slug: model_slug.to_string(),
            dense_dims: Some(Self::embedding_dim(lookup)),
            hnsw_m: 16,
            hnsw_ef_construct: 100,
            quantization,
            quant_oversampling,
            quant_rescore,
            request_timeout: Duration::from_secs(30),
            upsert_batch: 256,
        };
        Ok((settings, collection_override))
    }

    /// Embedding width (`KB_EMBEDDING_DIM`, 4096 by default).
    ///
    /// Read on its own by `apply-schema`: the vector index has to be defined
    /// with the width the service will store, and that has to be knowable
    /// before anything connects to an inference provider.
    pub fn embedding_dim<F>(lookup: &F) -> u32
    where
        F: Fn(&str) -> Option<String>,
    {
        // `Number(process.env.KB_EMBEDDING_DIM || 4096)` accepts a padded
        // value, so trim before parsing: a value like "8\n" from an env file
        // must not silently fall back to 4096 and mismatch the vector index.
        lookup("KB_EMBEDDING_DIM")
            .map(|v| v.trim().to_string())
            .and_then(|v| v.parse().ok())
            .unwrap_or(4096)
    }

    /// Read configuration from process environment variables.
    pub fn from_env() -> Result<Self> {
        Self::from_lookup(|k| std::env::var(k).ok())
    }

    /// Read configuration from a lookup function.
    pub fn from_lookup<F>(lookup: F) -> Result<Self>
    where
        F: Fn(&str) -> Option<String>,
    {
        // `KB_TIER` (docs/kb-tiers.md) is a preset: it fills role defaults for
        // variables the operator did not set. Resolve what it will fill first,
        // then read everything through the overlay, so a preset-filled value
        // behaves exactly like one written in the environment.
        let tier = crate::tier::Tier::from_lookup(&lookup)?;
        if tier.is_some() {
            // An invalid or ambiguous `KB_EMBEDDERS` stops the boot here; the
            // overlay below would otherwise fall back to the default stack.
            crate::tier::Embedders::from_lookup(&lookup)?;
            // The same for `KB_EMBED_PRECISION`: a typo must not silently
            // serve the other build of the embedder (and against the wrong
            // index).
            crate::tier::EmbedPrecision::from_lookup(&lookup)?;
        }
        let tier_plan = tier.map(|tier| crate::tier::TierPlan::resolve(tier, &lookup));
        let lookup = crate::tier::with_preset(tier, &lookup);

        let database_url = Self::required_var(&lookup, "DATABASE_URL")?;
        // Qdrant is the only chunk store since 2026-10-25. An old deployment
        // that still says `KB_CHUNK_STORE=surreal` must stop here rather than
        // start with an empty index and answer every search with nothing.
        match lookup("KB_CHUNK_STORE").map(|v| v.trim().to_lowercase()) {
            None => {}
            Some(v) if v.is_empty() || v == "qdrant" => {}
            Some(other) => bail!(
                "KB_CHUNK_STORE={other:?} is not supported: SurrealDB was removed and Qdrant \
                 is the only chunk store. Unset KB_CHUNK_STORE, then run \
                 `kb-server reindex --dry-run` and `kb-server reindex` to rebuild Qdrant \
                 from the originals in S3 (see docs/rust-cutover.md)."
            ),
        }

        let embedding_api_key = lookup("KB_EMBEDDING_API_KEY")
            .filter(|s| !s.trim().is_empty())
            .or_else(|| {
                // The OpenRouter key may pay for embeddings, unless the tier
                // points the embedder at the operator's own hardware: never
                // send a hosted key to a loopback or LAN endpoint. An unset
                // tier keeps today's fallback.
                tier.is_none_or(crate::tier::Tier::needs_openrouter_key)
                    .then(|| lookup("OPENROUTER_API_KEY"))
                    .flatten()
                    .filter(|s| !s.trim().is_empty())
            });

        if embedding_api_key.is_none() {
            match tier {
                Some(crate::tier::Tier::Cloud) => bail!(
                    "KB_TIER=cloud needs OPENROUTER_API_KEY (or KB_EMBEDDING_API_KEY): \
                     the tier's embedder and reranker run at OpenRouter"
                ),
                // A local tier embeds on the operator's own hardware; no key.
                Some(_) => {}
                None => bail!(
                    "missing required environment variable: OPENROUTER_API_KEY (or KB_EMBEDDING_API_KEY)"
                ),
            }
        }

        let embedding_base_url = lookup("KB_EMBEDDING_BASE_URL")
            .unwrap_or_else(|| "https://openrouter.ai/api/v1/embeddings".into());
        let embedding_model =
            lookup("KB_EMBEDDING_MODEL").unwrap_or_else(|| "qwen/qwen3-embedding-8b".into());
        // The model server serves one checkpoint (`KB_EMBED_MODEL`) and the
        // server asks for it by the name in `KB_EMBEDDING_MODEL`, which the
        // tier preset fills from `KB_EMBED_PRECISION`. When the two name
        // different builds, every embedding request fails against a model
        // server that serves the other one: say so at boot.
        if let Some(served) = lookup("KB_EMBED_MODEL")
            .map(|value| value.trim().to_string())
            .filter(|value| !value.is_empty())
        {
            if served != embedding_model {
                tracing::warn!(
                    "KB_EMBED_MODEL={served} but the server asks for \
                     KB_EMBEDDING_MODEL={embedding_model}; the model server and the \
                     server must name the same build of the embedder"
                );
            }
        }
        let embedding_dim = Self::embedding_dim(&lookup);

        let port: u16 = lookup("PORT").and_then(|v| v.parse().ok()).unwrap_or(8080);
        let bind_addr = format!("0.0.0.0:{port}");

        // Retrieval knobs. Names and defaults come from
        // src/lib/rag/config.ts and src/lib/rag/config-surface.ts.
        let hybrid_bm25_enabled =
            lookup("KB_HYBRID_BM25_ENABLED").is_none_or(|v| v.trim() != "false");
        let default_max_chunks = int_var(&lookup, "KB_DEFAULT_MAX_CHUNKS", 8)?;
        let neighbour_window = int_var(&lookup, "KB_NEIGHBOR_WINDOW", 1)?;
        let rerank_initial_k = int_var(&lookup, "KB_RERANK_INITIAL_K", 20)?;
        // RRF constant for the vector + keyword fusion. 60 is the measured local
        // default (4c01a7d); a deployment whose embedder prefers a sharper
        // fusion (k=2 won offline with e5-large on MIRACL-id) sets it here.
        let rrf_k: u32 = int_var(&lookup, "KB_RRF_K", 60u32)?.max(1);
        let rerank_final_k = int_var(&lookup, "KB_RERANK_FINAL_K", 5)?;
        // The cap on the reranked head (issue #31). The head is
        // `max(KB_RERANK_FINAL_K, KB_RERANK_MAX_K)` wide: the candidates that
        // come back with a `rerankScore` and are ordered by it. The default (10)
        // covers the default answer (8 chunks) and stops where the
        // measurement says the reranker's ordering stops beating the fused
        // order (`docs/eval-ab/rerank-max-k/README.md`). `0` means no cap: the
        // head is the whole pool. It costs no extra rerank compute, because
        // those candidates were already sent and already scored.
        let rerank_max_k = int_var(&lookup, "KB_RERANK_MAX_K", 10u32)?.min(100);
        // RET-17: default per-document diversity cap. Unset or 0 leaves the
        // ranking unchanged; a request's `maxPerDocument` wins over this.
        // Clamped to the request's accepted range so a typo cannot ask for a
        // cap larger than any answer.
        let max_per_document = int_var(&lookup, "KB_MAX_PER_DOCUMENT", 0u32)?.min(50);
        let figure_limit = int_var(&lookup, "KB_FIGURE_MAX_PER_ANSWER", 3)?;
        let figures_in_ranking = bool_flag(&lookup, "KB_FIGURES_IN_RANKING", true);
        let query_expansion_enabled = bool_flag(&lookup, "KB_QUERY_EXPANSION_ENABLED", false);
        let query_expansion_model = lookup("KB_QUERY_EXPANSION_MODEL")
            .filter(|s| !s.trim().is_empty())
            .unwrap_or_else(|| "openai/gpt-4.1-nano".into());
        let query_expansion_paraphrases = int_var(&lookup, "KB_QUERY_EXPANSION_PARAPHRASES", 3)?;

        let rerank_enabled = bool_flag(&lookup, "KB_RERANK_ENABLED", false);
        // Adaptive arm choice (RET-5). Off by default: the pipeline must be
        // byte-identical to the previous release unless an operator opts in
        // (or a request sends `adaptiveArms`).
        let adaptive_arms = bool_flag(&lookup, "KB_ADAPTIVE_ARMS", false);
        // The tree arm (DEC-4). Off by default: the classifier gate and the
        // outline ingest cost are both opt-in, and a pipeline identical to the
        // previous release is the default the tests pin.
        let tree_arm = if bool_flag(&lookup, "KB_TREE_ARM", false) {
            let weight = float_var(&lookup, "KB_TREE_ARM_WEIGHT", 0.5)?;
            if !weight.is_finite() || weight < 0.0 {
                bail!("KB_TREE_ARM_WEIGHT must be a finite number >= 0, got {weight}");
            }
            Some(kb_engine::TreeArmConfig {
                weight,
                nodes: int_var(&lookup, "KB_TREE_ARM_NODES", 5u32)?.max(1) as usize,
                ..kb_engine::TreeArmConfig::default()
            })
        } else {
            None
        };
        // Defaults keep the pre-L.4 behaviour (every candidate, full text, the
        // reranker client's own 20 s ceiling). A CPU-only box opts into a budget,
        // e.g. 5 candidates of 200 chars (`docs/eval-baseline.md` §8).
        let rerank_candidate_limit = int_var(&lookup, "KB_RERANK_CANDIDATE_LIMIT", 0u32)?.min(50);
        let rerank_char_budget = int_var(&lookup, "KB_RERANK_CHAR_BUDGET", 0)? as usize;
        // RET-12: prepend the document/section breadcrumb to what the reranker
        // sees. Off until the A/B shows it helps (`docs/core/specs/v1-roadmap.md`
        // RET-12). An unknown value is a startup error, like the other enum
        // settings above (`KB_GRAPH_STORE`, `KB_ENTITY_EXTRACTOR`).
        let rerank_breadcrumbs = match lookup("KB_RERANK_BREADCRUMBS")
            .map(|v| v.trim().to_lowercase())
            .as_deref()
        {
            None | Some("") | Some("off") | Some("false") => false,
            Some("on") | Some("true") => true,
            Some(other) => {
                bail!("KB_RERANK_BREADCRUMBS must be \"off\" or \"on\", got {other:?}")
            }
        };
        let rerank_timeout_ms = int_var(&lookup, "KB_RERANK_TIMEOUT_MS", 20_000)? as u64;

        // `KB_MIN_SIMILARITY` is not a documented variable. The minimum is the
        // constant used by the TypeScript retriever (`minSimilarity = 0.30`).
        let min_similarity: f32 = 0.30;

        // Optional relevance floor (RET-2). Unset means no floor, which is
        // rank-identical to every release before it. A request's `minScore`
        // overrides it for that request. Calibration is still pending, so the
        // default is deliberately unset rather than a guessed number.
        let min_score = lookup("KB_MIN_SCORE")
            .map(|v| v.trim().to_string())
            .filter(|v| !v.is_empty())
            .map(|v| {
                v.parse::<f32>()
                    .map_err(|_| anyhow::anyhow!("KB_MIN_SCORE must be a number, got {v:?}"))
            })
            .transpose()?;
        if min_score.is_some_and(|v| !v.is_finite()) {
            bail!("KB_MIN_SCORE must be a finite number");
        }

        // Confidence bands (RET-18). An operator who has run
        // `kb-server eval calibrate-confidence` points here at its
        // `calibration.json`. Refusing a malformed file at boot keeps a bad fit
        // from quietly turning every answer into an uncalibrated hint.
        let confidence_table = match lookup("KB_CONFIDENCE_CALIBRATION")
            .map(|path| path.trim().to_string())
            .filter(|path| !path.is_empty())
        {
            None => kb_core::CalibrationTable::built_in(),
            Some(path) => {
                let text = std::fs::read_to_string(&path).map_err(|err| {
                    anyhow::anyhow!("KB_CONFIDENCE_CALIBRATION: read {path}: {err}")
                })?;
                kb_core::CalibrationTable::from_json(&text)
                    .map_err(|err| anyhow::anyhow!("KB_CONFIDENCE_CALIBRATION ({path}): {err}"))?
            }
        };

        let engine = EngineSettings {
            candidate_pool_size: rerank_initial_k,
            rrf_k,
            rerank_candidate_limit,
            rerank_char_budget,
            rerank_breadcrumbs,
            rerank_timeout_ms,
            rerank_final_k,
            rerank_max_k,
            max_chunks: default_max_chunks,
            max_per_document,
            min_similarity,
            min_score,
            neighbour_window,
            figure_limit,
            figures_in_ranking,
            expansion_enabled: query_expansion_enabled,
            expansion_paraphrases: query_expansion_paraphrases,
            hybrid_bm25_enabled,
            rerank_enabled,
            adaptive_arms,
        };

        let pg = PgSettings {
            database_url,
            max_connections: 10,
            connect_timeout: Duration::from_secs(5),
            acquire_timeout: Duration::from_secs(5),
        };

        // Object storage. Empty credentials stay empty: the adapter then sends
        // anonymous requests, which is what the Bun adapter does too.
        let s3 = S3Settings {
            endpoint: lookup("S3_ENDPOINT").unwrap_or_else(|| "http://localhost:9000".into()),
            region: lookup("S3_REGION").unwrap_or_else(|| "us-east-1".into()),
            bucket: lookup("S3_BUCKET").unwrap_or_else(|| "rantai-kb".into()),
            access_key_id: lookup("S3_ACCESS_KEY_ID").unwrap_or_default(),
            secret_access_key: lookup("S3_SECRET_ACCESS_KEY").unwrap_or_default(),
            force_path_style: lookup("S3_ENABLE_PATH_STYLE").as_deref() != Some("0"),
            request_timeout: Duration::from_secs(30),
        };

        let embedder = EmbedderConfig {
            base_url: embedding_base_url,
            model: embedding_model.clone(),
            api_key: embedding_api_key.clone(),
            dimension: embedding_dim,
            batch_size: int_var(&lookup, "KB_EMBEDDING_BATCH_SIZE", 32)?.max(1),
            // Both tunable for slow local backends: a consumer GPU embedding
            // a long PDF needs more than 15 s per batch once several batches
            // queue on it (docs/local-models.md).
            // Bun reads `KB_EMBED_CONCURRENCY`; honour it when the Rust name is unset,
            // so one .env drives both runtimes.
            embed_concurrency: if lookup("KB_EMBEDDING_CONCURRENCY").is_some() {
                int_var(&lookup, "KB_EMBEDDING_CONCURRENCY", 4u32)?
            } else {
                int_var(&lookup, "KB_EMBED_CONCURRENCY", 4u32)?
            }
            .clamp(1, 32),
            query_prefix: lookup("KB_EMBEDDING_QUERY_PREFIX").unwrap_or_default(),
            passage_prefix: lookup("KB_EMBEDDING_PASSAGE_PREFIX").unwrap_or_default(),
            send_input_type: bool_flag(&lookup, "KB_EMBEDDING_INPUT_TYPE", false),
            format: match lookup("KB_EMBEDDING_FORMAT")
                .unwrap_or_else(|| "openai".into())
                .trim()
                .to_ascii_lowercase()
                .as_str()
            {
                "openai" | "" => kb_inference::EmbedFormat::OpenAi,
                "omniembed" | "v2" => kb_inference::EmbedFormat::OmniEmbed,
                other => bail!("KB_EMBEDDING_FORMAT must be openai or omniembed, got {other:?}"),
            },
            request_timeout: Duration::from_millis(
                int_var(&lookup, "KB_EMBEDDING_TIMEOUT_MS", 15_000u64)?.max(1_000),
            ),
        };

        let reranker = read_reranker(&lookup)?;

        let expansion = ExpansionSettings {
            enabled: query_expansion_enabled,
            api_key: embedding_api_key,
            endpoint: "https://openrouter.ai/api/v1/chat/completions".into(),
            model: query_expansion_model,
            paraphrase_count: query_expansion_paraphrases,
            timeout: Duration::from_secs(8),
        };

        let extract = ExtractConfig::from_lookup(&lookup);

        let (qdrant, qdrant_collection_override) =
            Self::qdrant_from_lookup(&lookup, &embedding_model)?;

        let entity = ExtractorSettings::from_lookup(&lookup);
        let entity_extractor = match lookup("KB_ENTITY_EXTRACTOR")
            .map(|v| v.trim().to_lowercase())
            .as_deref()
        {
            None | Some("") | Some("llm") | Some("openrouter") => EntityExtractorChoice::Llm,
            Some("heuristic") | Some("local") | Some("free") => EntityExtractorChoice::Heuristic,
            Some(other) => {
                bail!("KB_ENTITY_EXTRACTOR must be \"llm\" or \"heuristic\", got {other:?}")
            }
        };
        let graph_store = match lookup("KB_GRAPH_STORE")
            .map(|v| v.trim().to_lowercase())
            .as_deref()
        {
            None | Some("") | Some("none") => GraphStoreChoice::None,
            Some("pg") | Some("postgres") => GraphStoreChoice::Pg,
            Some(other) => bail!("KB_GRAPH_STORE must be \"none\" or \"pg\", got {other:?}"),
        };
        let graph_arm = GraphArmSettings {
            enabled: bool_flag(&lookup, "KB_GRAPH_ARM", false),
            max_seeds: int_var(&lookup, "KB_GRAPH_MAX_SEEDS", 8)?.max(1) as usize,
            tolerance: float_var(&lookup, "KB_GRAPH_PPR_EPS", 1e-3)?,
            damping: float_var(&lookup, "KB_GRAPH_PPR_DAMPING", 0.85)?,
            cache_entries: int_var(&lookup, "KB_GRAPH_CACHE_ENTRIES", 16)?.max(1) as usize,
            cache_bytes: int_var(&lookup, "KB_GRAPH_CACHE_BYTES", 256 * 1024 * 1024)?.max(0)
                as usize,
            candidates: int_var(&lookup, "KB_GRAPH_CANDIDATES", 20)?.max(1) as usize,
        };
        // An arm with no store behind it is not a degraded arm, it is a
        // misconfiguration that would silently return nothing. Say so at boot.
        if graph_arm.enabled && graph_store == GraphStoreChoice::None {
            bail!("KB_GRAPH_ARM=1 needs a graph store: set KB_GRAPH_STORE=pg");
        }
        let global_arm = GlobalArmSettings {
            enabled: bool_flag(&lookup, "KB_GLOBAL_ARM", false),
            communities: int_var(&lookup, "KB_GLOBAL_ARM_COMMUNITIES", 3)?.max(1) as usize,
            weight: float_var(&lookup, "KB_GLOBAL_ARM_WEIGHT", 0.5)?.clamp(0.0, 1.0),
            chunks: int_var(&lookup, "KB_GLOBAL_ARM_CHUNKS", 200)?.max(1) as usize,
        };
        // DEC-6: one startup line for whichever deprecated arms are enabled.
        // The arms still work today; the warning says why they are frozen.
        let deprecated = deprecated_arms_enabled(graph_arm.enabled, global_arm.enabled);
        if !deprecated.is_empty() {
            tracing::warn!(
                arms = %deprecated.join(", "),
                "KB_GRAPH_ARM / KB_GLOBAL_ARM are deprecated (DEC-6): HotpotQA -8.5 pp R@5 \
                 and +400 ms p95 (docs/eval-baseline.md, EVAL-3); these arms may be removed \
                 after v1.0"
            );
        }
        // Communities are built from the Postgres entity graph and stored in
        // Postgres. Without `KB_GRAPH_STORE=pg` there is neither a graph to build
        // from nor a table to read, so an enabled arm would silently return
        // nothing on every query — say so at boot instead.
        if global_arm.enabled && graph_store == GraphStoreChoice::None {
            bail!(
                "KB_GLOBAL_ARM=1 needs the Postgres entity graph: set KB_GRAPH_STORE=pg \
                 (communities are built from KbEntity/KbMention, which only exist when \
                 entity extraction writes them)"
            );
        }
        let worker = read_worker(&lookup, extract.quality_options())?;
        let version = lookup("KB_VERSION")
            .filter(|v| !v.trim().is_empty())
            .unwrap_or_else(|| crate::state::DEFAULT_VERSION.to_string());

        let cache = lookup("KB_CACHE_DIR")
            .map(|v| v.trim().to_string())
            .filter(|v| !v.is_empty())
            .map(|dir| CacheConfig {
                dir: dir.into(),
                embedding_tag: lookup("KB_EMBEDDING_CACHE_TAG").unwrap_or_default(),
            });

        let pages = match lookup("KB_PAGE_EMBEDDING_MODEL")
            .map(|v| v.trim().to_string())
            .filter(|v| !v.is_empty())
        {
            None => {
                // A vision rerank with no page arm has no images to read and
                // no page order to blend: say so at boot rather than leave an
                // operator waiting for a stage that will never run.
                if lookup("KB_PAGE_VISION_RERANK_MODEL")
                    .map(|v| !v.trim().is_empty())
                    .unwrap_or(false)
                {
                    tracing::warn!(
                        "KB_PAGE_VISION_RERANK_MODEL is set but the page arm is off \
                         (KB_PAGE_EMBEDDING_MODEL unset); vision rerank stays off"
                    );
                }
                if lookup("KB_PAGE_CAPTION_MODEL")
                    .map(|v| !v.trim().is_empty())
                    .unwrap_or(false)
                {
                    tracing::warn!(
                        "KB_PAGE_CAPTION_MODEL is set but the page arm is off \
                         (KB_PAGE_EMBEDDING_MODEL unset); page captions stay off"
                    );
                }
                None
            }
            Some(model) => {
                let format = match lookup("KB_PAGE_EMBEDDING_FORMAT")
                    .map(|v| v.trim().to_lowercase())
                    .as_deref()
                {
                    None | Some("") | Some("openrouter") => {
                        kb_inference::PageEmbedFormat::OpenRouter
                    }
                    Some("vllm") => kb_inference::PageEmbedFormat::VllmChat,
                    Some("omniembed") => kb_inference::PageEmbedFormat::OmniEmbed,
                    Some(other) => bail!(
                        "KB_PAGE_EMBEDDING_FORMAT must be \"openrouter\", \"vllm\" or \"omniembed\", got {other:?}"
                    ),
                };
                // The OpenRouter key only ever goes to the OpenRouter shape: a
                // local vLLM page embedder (Studio/Station) gets its own key or
                // none, never the paid one.
                let api_key = lookup("KB_PAGE_EMBEDDING_API_KEY")
                    .filter(|s| !s.trim().is_empty())
                    .or_else(|| match format {
                        kb_inference::PageEmbedFormat::OpenRouter => {
                            lookup("OPENROUTER_API_KEY").filter(|s| !s.trim().is_empty())
                        }
                        kb_inference::PageEmbedFormat::VllmChat
                        | kb_inference::PageEmbedFormat::OmniEmbed => None,
                    });
                let vision_timeout = Duration::from_millis(
                    int_var(&lookup, "KB_PAGE_VISION_RERANK_TIMEOUT_MS", 8_000u64)?.max(100),
                );
                let vision = match lookup("KB_PAGE_VISION_RERANK_MODEL")
                    .map(|v| v.trim().to_string())
                    .filter(|v| !v.is_empty())
                {
                    None => None,
                    Some(vision_model) => Some(PageVisionSettings {
                        scorer: kb_inference::VisionScorerSettings {
                            base_url: lookup("KB_PAGE_VISION_RERANK_BASE_URL")
                                .filter(|v| !v.trim().is_empty())
                                .unwrap_or_else(|| {
                                    kb_inference::DEFAULT_VISION_BASE_URL.to_string()
                                }),
                            model: vision_model,
                            api_key: lookup("KB_PAGE_VISION_RERANK_API_KEY")
                                .filter(|s| !s.trim().is_empty())
                                .or_else(|| {
                                    lookup("OPENROUTER_API_KEY").filter(|s| !s.trim().is_empty())
                                }),
                            request_timeout: vision_timeout,
                            no_reasoning: bool_flag(
                                &lookup,
                                "KB_PAGE_VISION_RERANK_NO_REASONING",
                                false,
                            ),
                        },
                        config: kb_engine::PageVisionRerankConfig {
                            depth: int_var(&lookup, "KB_PAGE_VISION_RERANK_DEPTH", 20usize)?
                                .clamp(2, 100),
                            weight: float_var(&lookup, "KB_PAGE_VISION_RERANK_WEIGHT", 0.6)?
                                .clamp(0.0, 1.0),
                            rrf_k: int_var(&lookup, "KB_PAGE_VISION_RERANK_K", 5u32)?.max(1),
                            timeout: vision_timeout,
                        },
                    }),
                };
                let caption = match lookup("KB_PAGE_CAPTION_MODEL")
                    .map(|v| v.trim().to_string())
                    .filter(|v| !v.is_empty())
                {
                    None => None,
                    Some(caption_model) => {
                        let concurrency =
                            int_var(&lookup, "KB_PAGE_CAPTION_CONCURRENCY", 8usize)?.clamp(1, 64);
                        let timeout = Duration::from_millis(
                            int_var(&lookup, "KB_PAGE_CAPTION_TIMEOUT_MS", 30_000u64)?.max(1_000),
                        );
                        let text_chunks = bool_flag(&lookup, "KB_PAGE_CAPTION_TEXT_CHUNKS", true);
                        let rerank_text = bool_flag(&lookup, "KB_PAGE_CAPTION_RERANK_TEXT", true);
                        if !text_chunks && !rerank_text {
                            // Describing pages nobody reads would be a paid call
                            // with no effect: say so and stay off.
                            tracing::warn!(
                                "KB_PAGE_CAPTION_MODEL is set but both KB_PAGE_CAPTION_TEXT_CHUNKS \
                                 and KB_PAGE_CAPTION_RERANK_TEXT are off; page captions stay off"
                            );
                            None
                        } else {
                            tracing::info!(
                                model = %caption_model,
                                concurrency,
                                text_chunks,
                                rerank_text,
                                "page captioning on"
                            );
                            Some(PageCaptionSettings {
                                describer: kb_inference::PageDescriberSettings {
                                    base_url: lookup("KB_PAGE_CAPTION_BASE_URL")
                                        .filter(|v| !v.trim().is_empty())
                                        .unwrap_or_else(|| {
                                            kb_inference::DEFAULT_PAGE_CAPTION_BASE_URL.to_string()
                                        }),
                                    model: caption_model,
                                    api_key: lookup("KB_PAGE_CAPTION_API_KEY")
                                        .filter(|s| !s.trim().is_empty())
                                        .or_else(|| {
                                            lookup("OPENROUTER_API_KEY")
                                                .filter(|s| !s.trim().is_empty())
                                        }),
                                    request_timeout: timeout,
                                    max_tokens: int_var(
                                        &lookup,
                                        "KB_PAGE_CAPTION_MAX_TOKENS",
                                        300u32,
                                    )?
                                    .max(1),
                                    no_reasoning: bool_flag(
                                        &lookup,
                                        "KB_PAGE_CAPTION_NO_REASONING",
                                        false,
                                    ),
                                },
                                config: kb_engine::PageCaptionConfig {
                                    concurrency,
                                    timeout,
                                    rerank_text,
                                    text_chunks,
                                },
                            })
                        }
                    }
                };
                Some(PageArmSettings {
                    embedder: kb_inference::PageEmbedderSettings {
                        base_url: lookup("KB_PAGE_EMBEDDING_BASE_URL")
                            .unwrap_or_else(|| "https://openrouter.ai/api/v1/embeddings".into()),
                        model,
                        api_key,
                        dimension: int_var(&lookup, "KB_PAGE_EMBEDDING_DIM", 1024u32)?.max(1),
                        format,
                        batch_size: int_var(&lookup, "KB_PAGE_EMBEDDING_BATCH_SIZE", 4u32)?
                            .clamp(1, 64),
                        // OpenRouter/voyage: no 429 up to 32 requests in flight and 23
                        // pages/s at 16 with flat latency (2026-10-24,
                        // docs/eval-ab/ingest-big-pdf). A local vLLM GPU is shared
                        // with the chat model, so it keeps the old 4.
                        concurrency: int_var(
                            &lookup,
                            "KB_PAGE_EMBEDDING_CONCURRENCY",
                            match format {
                                kb_inference::PageEmbedFormat::OpenRouter => 16u32,
                                // One local model serves text and pages, so it
                                // is the shared GPU: keep the conservative 4.
                                kb_inference::PageEmbedFormat::VllmChat
                                | kb_inference::PageEmbedFormat::OmniEmbed => 4u32,
                            },
                        )?
                        .clamp(1, 32),
                        request_timeout: Duration::from_millis(
                            int_var(&lookup, "KB_PAGE_EMBEDDING_TIMEOUT_MS", 60_000u64)?.max(1_000),
                        ),
                    },
                    dpi: int_var(&lookup, "KB_PAGE_IMAGE_DPI", 96u32)?.clamp(36, 300),
                    max_pages: int_var(&lookup, "KB_PAGE_IMAGE_MAX_PAGES", 500u32)?,
                    text_chars: int_var(&lookup, "KB_PAGE_TEXT_CHARS", 6000usize)?,
                    arm: kb_engine::PageArmConfig {
                        image_weight: float_var(&lookup, "KB_PAGE_ARM_WEIGHT", 0.5)?
                            .clamp(0.0, 1.0),
                        rrf_k: int_var(&lookup, "KB_PAGE_ARM_RRF_K", 5u32)?.max(1),
                        candidates: int_var(&lookup, "KB_PAGE_ARM_CANDIDATES", 100usize)?
                            .clamp(1, 500),
                        timeout: Duration::from_millis(
                            int_var(&lookup, "KB_PAGE_ARM_TIMEOUT_MS", 10_000u64)?.max(100),
                        ),
                        rerank: if bool_flag(&lookup, "KB_PAGE_RERANK", true) {
                            Some(kb_engine::PageRerankConfig {
                                depth: int_var(&lookup, "KB_PAGE_RERANK_DEPTH", 30usize)?
                                    .clamp(2, 100),
                                weight: float_var(&lookup, "KB_PAGE_RERANK_WEIGHT", 0.7)?
                                    .clamp(0.0, 1.0),
                                rrf_k: int_var(&lookup, "KB_PAGE_RERANK_RRF_K", 1u32)?.max(1),
                                chars: int_var(&lookup, "KB_PAGE_RERANK_CHARS", 3000usize)?
                                    .max(100),
                                timeout: Duration::from_millis(
                                    int_var(&lookup, "KB_PAGE_RERANK_TIMEOUT_MS", 20_000u64)?
                                        .max(100),
                                ),
                            })
                        } else {
                            None
                        },
                    },
                    vision,
                    caption,
                })
            }
        };

        let visuals = visual_config(&lookup)?;
        let tables = TablesConfig {
            enabled: bool_flag(&lookup, "KB_TABLES", true),
            cache_dir: lookup("KB_CACHE_DIR")
                .map(|v| v.trim().to_string())
                .filter(|v| !v.is_empty())
                .map(|dir| std::path::PathBuf::from(dir).join("tables"))
                .unwrap_or_else(|| std::env::temp_dir().join("rantai-kb-tables")),
            query_timeout_ms: int_var(
                &lookup,
                "KB_TABLE_QUERY_TIMEOUT_MS",
                kb_core::tables::QUERY_TIMEOUT_MS,
            )?,
        };
        // The upload dedupe decides whether an upload of bytes the tenant
        // already has is refused. An unknown value stops the boot: a typo in
        // this toggle must not read as "off".
        let upload_dedupe = match lookup(kb_core::policy::UploadDedupe::ENV_VAR) {
            None => kb_core::policy::UploadDedupe::default(),
            Some(value) => kb_core::policy::UploadDedupe::parse(&value).ok_or_else(|| {
                anyhow::anyhow!(
                    "{} must be \"reject\" or \"off\", got {value:?}",
                    kb_core::policy::UploadDedupe::ENV_VAR
                )
            })?,
        };
        Ok(Config {
            pages,
            visuals,
            tables,
            cache,
            qdrant,
            qdrant_collection_override,
            bind_addr,
            pg,
            s3,
            embedder,
            reranker,
            expansion,
            engine,
            extract,
            entity,
            entity_extractor,
            graph_store,
            graph_arm,
            tree_arm,
            global_arm,
            worker,
            version,
            request_timeout: Duration::from_secs(30),
            tier: tier_plan,
            upload_dedupe,
            mcp_enabled: bool_flag(&lookup, "KB_MCP", false),
            confidence_table,
        })
    }

    /// The id to match against a calibration entry when reranking ran.
    /// `None` when there is no reranker: a dense answer must be matched by the
    /// embedding model id instead.
    #[must_use]
    pub fn rerank_model_id(&self) -> Option<&str> {
        match &self.reranker {
            RerankerConfig::Disabled => None,
            RerankerConfig::Llm { model, .. }
            | RerankerConfig::Tei { model, .. }
            | RerankerConfig::Vllm { model, .. }
            | RerankerConfig::Cohere { model, .. } => Some(model.as_str()),
        }
    }

    /// The embedding model id, used for dense and fused answers.
    #[must_use]
    pub fn embedding_model_id(&self) -> &str {
        &self.embedder.model
    }

    /// Print one INFO line describing what `KB_TIER` filled. A no-op without a
    /// tier, so an unset `KB_TIER` logs exactly what it logged before.
    pub fn log_tier(&self) {
        if let Some(plan) = self.tier.as_ref() {
            plan.log();
        }
    }

    /// Every base URL this resolved config can send document or query content
    /// to, in role order. Features that are off contribute nothing: a disabled
    /// reranker, the page arm without a model, entity extraction without a
    /// graph store, and an extraction chain with no configured parser.
    #[must_use]
    pub fn outbound_content_urls(&self) -> Vec<String> {
        let mut urls = vec![self.embedder.base_url.clone()];

        match &self.reranker {
            RerankerConfig::Disabled => {}
            RerankerConfig::Llm { .. } => {
                urls.push(kb_inference::OPENROUTER_CHAT_URL.to_string());
            }
            RerankerConfig::Tei { base_url, .. } | RerankerConfig::Vllm { base_url, .. } => {
                urls.push(base_url.clone());
            }
            RerankerConfig::Cohere { endpoint, .. } => urls.push(
                endpoint
                    .clone()
                    .unwrap_or_else(|| kb_inference::DEFAULT_COHERE_ENDPOINT.to_string()),
            ),
        }

        if self.expansion.enabled {
            urls.push(self.expansion.endpoint.clone());
        }

        if let Some(pages) = self.pages.as_ref() {
            urls.push(pages.embedder.base_url.clone());
            if let Some(vision) = pages.vision.as_ref() {
                urls.push(vision.scorer.base_url.clone());
            }
            if let Some(caption) = pages.caption.as_ref() {
                urls.push(caption.describer.base_url.clone());
            }
        }

        if self.worker.enabled {
            urls.extend(extract_outbound_urls(&self.extract));
            // The LLM entity extractor is built (and paid for) only when the
            // worker writes to a graph store, and only when it is switched on.
            if self.entity_extractor == EntityExtractorChoice::Llm
                && self.worker.entity_extraction_enabled
                && self.graph_store == GraphStoreChoice::Pg
            {
                urls.push(self.entity.base_url.clone());
            }
        }

        urls
    }

    /// Hosts from [`outbound_content_urls`](Self::outbound_content_urls) that
    /// are not on this platform, sorted and de-duplicated. Reported by
    /// `GET /health` as `egress`.
    #[must_use]
    pub fn egress_hosts(&self) -> Vec<String> {
        crate::egress::non_local_hosts(self.outbound_content_urls())
    }
}

/// Outbound URLs that the document extraction chain can contact for OCR or
/// layout parsing. Shared between stateful and stateless health reporting.
pub(crate) fn extract_outbound_urls(extract: &ExtractConfig) -> Vec<String> {
    let mut urls = Vec::new();
    let enabled = |name: &str| extract.layout_extractor_order.iter().any(|n| n == name);
    if enabled("sidecar") && !extract.mineru_base_url.trim().is_empty() {
        urls.push(extract.mineru_base_url.clone());
    }
    if enabled("mineru-api") && !extract.mineru_api_key.trim().is_empty() {
        urls.push(extract.mineru_api_base.clone());
    }
    if enabled("mistral") && !extract.mistral_ocr_key.trim().is_empty() {
        urls.push(extract.mistral_ocr_base.clone());
    }
    if !extract.ocr_base_url.trim().is_empty() {
        urls.push(extract.ocr_base_url.clone());
    }
    if !extract.openrouter_api_key.trim().is_empty() {
        urls.push(kb_extract::OPENROUTER_VISION_URL.to_string());
    }
    urls
}

/// DEC-6: the names of the deprecated retrieval arms an operator enabled.
///
/// Kept pure so the warning condition can be tested without capturing log
/// output. An empty vector means no warning; one entry per enabled arm is
/// joined into the single startup warning line.
#[must_use]
pub(crate) fn deprecated_arms_enabled(graph: bool, global: bool) -> Vec<&'static str> {
    let mut arms = Vec::with_capacity(2);
    if graph {
        arms.push("KB_GRAPH_ARM");
    }
    if global {
        arms.push("KB_GLOBAL_ARM");
    }
    arms
}

pub(crate) fn bool_flag<F>(lookup: &F, name: &str, default: bool) -> bool
where
    F: Fn(&str) -> Option<String>,
{
    match lookup(name) {
        None => default,
        Some(v) if v.trim().is_empty() => default,
        Some(v) => matches!(
            v.trim().to_lowercase().as_str(),
            "true" | "1" | "yes" | "on"
        ),
    }
}

fn float_var<F>(lookup: &F, name: &str, default: f32) -> Result<f32>
where
    F: Fn(&str) -> Option<String>,
{
    match lookup(name) {
        None => Ok(default),
        Some(v) if v.trim().is_empty() => Ok(default),
        Some(v) => v
            .trim()
            .parse::<f32>()
            .map_err(|_| anyhow::anyhow!("{name} must be a number, got {v:?}")),
    }
}

pub(crate) fn int_var<F, T>(lookup: &F, name: &str, default: T) -> Result<T>
where
    F: Fn(&str) -> Option<String>,
    T: std::str::FromStr + Copy,
{
    match lookup(name) {
        None => Ok(default),
        Some(v) if v.trim().is_empty() => Ok(default),
        Some(v) => v
            .trim()
            .parse::<T>()
            .map_err(|_| anyhow::anyhow!("{name} must be an integer, got {v:?}")),
    }
}

/// Reads `KB_RERANK_*` as `src/lib/rag/rerankers/index.ts` does.
/// `tei`, `vllm` and `cohere` select their adapters. `openrouter`, unset and
/// unknown providers all use the LLM reranker, as in TypeScript.
pub(crate) fn read_reranker<F>(lookup: &F) -> Result<RerankerConfig>
where
    F: Fn(&str) -> Option<String>,
{
    if !bool_flag(lookup, "KB_RERANK_ENABLED", false) {
        return Ok(RerankerConfig::Disabled);
    }

    let kind = lookup("KB_RERANK_PROVIDER")
        .unwrap_or_default()
        .trim()
        .to_lowercase();
    let model = lookup("KB_RERANK_MODEL").filter(|s| !s.trim().is_empty());
    let base_url = lookup("KB_RERANK_BASE_URL").filter(|s| !s.trim().is_empty());
    let api_key = lookup("KB_RERANK_API_KEY")
        .filter(|s| !s.trim().is_empty())
        .or_else(|| lookup("COHERE_API_KEY").filter(|s| !s.trim().is_empty()));

    match kind.as_str() {
        "tei" => Ok(RerankerConfig::Tei {
            base_url: base_url.unwrap_or_else(|| "http://tei-rerank:80".into()),
            model: model.unwrap_or_else(|| "BAAI/bge-reranker-v2-m3".into()),
        }),
        "vllm" => Ok(RerankerConfig::Vllm {
            base_url: base_url.unwrap_or_else(|| "http://localhost:8200".into()),
            model: model.unwrap_or_else(|| "nvidia/llama-nemotron-rerank-1b-v2".into()),
        }),
        "cohere" => {
            let endpoint = base_url;
            // OpenRouter's rerank router takes the Cohere request shape; the
            // cloud tier points this adapter at it with the same key that pays
            // for embeddings. Only that host receives that key.
            let openrouter = endpoint
                .as_deref()
                .is_some_and(|url| url.to_ascii_lowercase().contains("openrouter.ai"));
            let api_key = api_key
                .or_else(|| {
                    if openrouter {
                        lookup("OPENROUTER_API_KEY").filter(|s| !s.trim().is_empty())
                    } else {
                        None
                    }
                })
                .ok_or_else(|| {
                    anyhow::anyhow!(
                        "KB_RERANK_API_KEY or COHERE_API_KEY is required for cohere reranker \
                         (OPENROUTER_API_KEY is used when KB_RERANK_BASE_URL is openrouter.ai)"
                    )
                })?;
            Ok(RerankerConfig::Cohere {
                model: model.unwrap_or_else(|| "rerank-v3.5".into()),
                api_key,
                endpoint,
            })
        }
        _ => {
            let api_key = api_key
                .or_else(|| lookup("OPENROUTER_API_KEY").filter(|s| !s.trim().is_empty()))
                .unwrap_or_default();
            Ok(RerankerConfig::Llm {
                model: model.unwrap_or_else(|| "openai/gpt-4.1-nano".into()),
                api_key,
            })
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct HealthChecks {
    pub postgres: bool,
    pub vectors: bool,
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]
mod tests {
    use super::*;
    use std::collections::HashMap;

    #[test]
    fn test_missing_required_database_url_fails() {
        let mut map = HashMap::new();
        map.insert("OPENROUTER_API_KEY", "test-key");

        let err = Config::from_lookup(|k| map.get(k).copied().map(str::to_string)).unwrap_err();
        assert!(err.to_string().contains("DATABASE_URL"));
    }

    #[test]
    fn test_rrf_k_defaults_to_60_and_is_settable() {
        let load = |rrf: Option<&'static str>| {
            let mut map = HashMap::new();
            map.insert("DATABASE_URL", "postgres://user:pass@localhost/db");
            map.insert("OPENROUTER_API_KEY", "test-key");
            if let Some(v) = rrf {
                map.insert("KB_RRF_K", v);
            }
            Config::from_lookup(|k| map.get(k).copied().map(str::to_string))
                .expect("config should load")
                .engine
                .rrf_k
        };
        assert_eq!(load(None), 60);
        assert_eq!(load(Some("2")), 2);
        // RRF divides by k + rank; zero is clamped rather than allowed.
        assert_eq!(load(Some("0")), 1);
    }

    #[test]
    fn test_min_score_is_unset_by_default_and_settable() {
        let load = |value: Option<&'static str>| {
            let mut map = HashMap::new();
            map.insert("DATABASE_URL", "postgres://user:pass@localhost/db");
            map.insert("OPENROUTER_API_KEY", "test-key");
            if let Some(v) = value {
                map.insert("KB_MIN_SCORE", v);
            }
            Config::from_lookup(|k| map.get(k).copied().map(str::to_string))
                .expect("config should load")
                .engine
                .min_score
        };
        assert_eq!(load(None), None, "unset means no floor");
        assert_eq!(load(Some("")), None, "empty is the same as unset");
        assert_eq!(load(Some("0.42")), Some(0.42));

        let mut map = HashMap::new();
        map.insert("DATABASE_URL", "postgres://user:pass@localhost/db");
        map.insert("OPENROUTER_API_KEY", "test-key");
        map.insert("KB_MIN_SCORE", "not-a-number");
        let err = Config::from_lookup(|k| map.get(k).copied().map(str::to_string)).unwrap_err();
        assert!(err.to_string().contains("KB_MIN_SCORE"), "{err}");
    }

    fn confidence_test_path(name: &str) -> std::path::PathBuf {
        std::env::temp_dir().join(format!("kb-ret18-{}-{name}.json", std::process::id()))
    }

    #[test]
    fn test_confidence_calibration_file_loads_at_startup() {
        let path = confidence_test_path("valid");
        std::fs::write(
            &path,
            r#"[{"modelId":"m","scoreKind":"rerank","high":0.8,"medium":0.6,"low":0.42}]"#,
        )
        .expect("write calibration");
        let mut map = HashMap::new();
        map.insert("DATABASE_URL", "postgres://user:pass@localhost/db");
        map.insert("OPENROUTER_API_KEY", "test-key");
        let path_str = path.to_string_lossy().into_owned();
        map.insert("KB_CONFIDENCE_CALIBRATION", path_str.as_str());
        map.insert("KB_RERANK_ENABLED", "true");
        map.insert("KB_RERANK_MODEL", "m");
        let config = Config::from_lookup(|k| map.get(k).copied().map(str::to_string))
            .expect("config should load");
        assert_eq!(config.confidence_table.entries.len(), 1);
        assert_eq!(config.rerank_model_id(), Some("m"));
        let _ = std::fs::remove_file(&path);
    }

    #[test]
    fn test_bad_confidence_calibration_file_is_a_startup_error() {
        let path = confidence_test_path("invalid");
        std::fs::write(&path, r#"{"not":"an array"}"#).expect("write calibration");
        let mut map = HashMap::new();
        map.insert("DATABASE_URL", "postgres://user:pass@localhost/db");
        map.insert("OPENROUTER_API_KEY", "test-key");
        let path_str = path.to_string_lossy().into_owned();
        map.insert("KB_CONFIDENCE_CALIBRATION", path_str.as_str());
        let err = Config::from_lookup(|k| map.get(k).copied().map(str::to_string)).unwrap_err();
        assert!(
            err.to_string().contains("KB_CONFIDENCE_CALIBRATION"),
            "{err}"
        );
        let _ = std::fs::remove_file(&path);
    }

    #[test]
    fn test_the_rerank_head_cap_defaults_to_ten_and_zero_means_no_cap() {
        let load = |value: Option<&'static str>| {
            let mut map = HashMap::new();
            map.insert("DATABASE_URL", "postgres://user:pass@localhost/db");
            map.insert("OPENROUTER_API_KEY", "test-key");
            if let Some(v) = value {
                map.insert("KB_RERANK_MAX_K", v);
            }
            Config::from_lookup(|k| map.get(k).copied().map(str::to_string))
                .expect("config should load")
                .engine
                .rerank_max_k
        };
        assert_eq!(
            load(None),
            10,
            "the default head covers the default answer (8 chunks)"
        );
        assert_eq!(load(Some("0")), 0, "0 means no cap: the whole pool");
        assert_eq!(load(Some("25")), 25);
        assert_eq!(
            load(Some("9999")),
            100,
            "the cap is clamped, so a typo cannot ask for a thousand reranked hits"
        );
    }

    #[test]
    fn test_max_per_document_is_off_unset_or_zero_and_clamped() {
        let load = |value: Option<&'static str>| {
            let mut map = HashMap::new();
            map.insert("DATABASE_URL", "postgres://user:pass@localhost/db");
            map.insert("OPENROUTER_API_KEY", "test-key");
            if let Some(v) = value {
                map.insert("KB_MAX_PER_DOCUMENT", v);
            }
            Config::from_lookup(|k| map.get(k).copied().map(str::to_string))
                .expect("config should load")
                .engine
                .max_per_document
        };
        assert_eq!(load(None), 0, "unset means the cap is off");
        assert_eq!(load(Some("")), 0, "empty is the same as unset");
        assert_eq!(load(Some("0")), 0, "zero means off");
        assert_eq!(load(Some("3")), 3);
        assert_eq!(load(Some("9999")), 50, "clamped to the request range");
    }

    #[test]
    fn test_only_enabled_deprecated_arms_trigger_the_warning_condition() {
        assert!(
            deprecated_arms_enabled(false, false).is_empty(),
            "a default server warns about nothing"
        );
        assert_eq!(deprecated_arms_enabled(true, false), vec!["KB_GRAPH_ARM"]);
        assert_eq!(deprecated_arms_enabled(false, true), vec!["KB_GLOBAL_ARM"]);
        assert_eq!(
            deprecated_arms_enabled(true, true),
            vec!["KB_GRAPH_ARM", "KB_GLOBAL_ARM"]
        );
    }

    #[test]
    fn test_rerank_breadcrumbs_default_off_and_reject_unknown() {
        let load = |value: Option<&'static str>| {
            let mut map = HashMap::new();
            map.insert("DATABASE_URL", "postgres://user:pass@localhost/db");
            map.insert("OPENROUTER_API_KEY", "test-key");
            if let Some(v) = value {
                map.insert("KB_RERANK_BREADCRUMBS", v);
            }
            Config::from_lookup(|k| map.get(k).copied().map(str::to_string))
                .expect("config should load")
                .engine
                .rerank_breadcrumbs
        };
        assert!(!load(None), "off by default until the A/B result");
        assert!(!load(Some("")), "empty is the same as unset");
        assert!(!load(Some("off")));
        assert!(!load(Some("false")));
        assert!(load(Some("on")));
        assert!(load(Some("true")));
        assert!(
            load(Some(" ON ")),
            "values are case-insensitive and trimmed"
        );

        let mut map = HashMap::new();
        map.insert("DATABASE_URL", "postgres://user:pass@localhost/db");
        map.insert("OPENROUTER_API_KEY", "test-key");
        map.insert("KB_RERANK_BREADCRUMBS", "maybe");
        let err = Config::from_lookup(|k| map.get(k).copied().map(str::to_string)).unwrap_err();
        assert!(err.to_string().contains("KB_RERANK_BREADCRUMBS"), "{err}");
    }

    #[test]
    fn test_tree_arm_is_off_by_default_and_settable() {
        let load = |vars: &[(&'static str, &'static str)]| {
            let mut map = HashMap::new();
            map.insert("DATABASE_URL", "postgres://user:pass@localhost/db");
            map.insert("OPENROUTER_API_KEY", "test-key");
            for (k, v) in vars {
                map.insert(*k, *v);
            }
            Config::from_lookup(|k| map.get(k).copied().map(str::to_string))
                .expect("config should load")
                .tree_arm
        };
        assert_eq!(load(&[]), None, "the tree arm must be opt-in");
        assert_eq!(load(&[("KB_TREE_ARM", "false")]), None);
        let arm = load(&[
            ("KB_TREE_ARM", "true"),
            ("KB_TREE_ARM_WEIGHT", "0.25"),
            ("KB_TREE_ARM_NODES", "3"),
        ])
        .expect("the arm is on");
        assert!((arm.weight - 0.25).abs() < f32::EPSILON);
        assert_eq!(arm.nodes, 3);
        assert_eq!(arm.pages_per_node, 5, "the prototype's five gold pages");
        assert_eq!(arm.rrf_k, 60, "the pipeline's RRF constant");

        let mut map = HashMap::new();
        map.insert("DATABASE_URL", "postgres://user:pass@localhost/db");
        map.insert("OPENROUTER_API_KEY", "test-key");
        map.insert("KB_TREE_ARM", "true");
        map.insert("KB_TREE_ARM_WEIGHT", "-1");
        let err = Config::from_lookup(|k| map.get(k).copied().map(str::to_string)).unwrap_err();
        assert!(err.to_string().contains("KB_TREE_ARM_WEIGHT"), "{err}");
    }

    #[test]
    fn test_adaptive_arms_is_off_by_default_and_settable() {
        let load = |value: Option<&'static str>| {
            let mut map = HashMap::new();
            map.insert("DATABASE_URL", "postgres://user:pass@localhost/db");
            map.insert("OPENROUTER_API_KEY", "test-key");
            if let Some(v) = value {
                map.insert("KB_ADAPTIVE_ARMS", v);
            }
            Config::from_lookup(|k| map.get(k).copied().map(str::to_string))
                .expect("config should load")
                .engine
                .adaptive_arms
        };
        assert!(!load(None), "adaptive arms must be opt-in");
        assert!(!load(Some("")), "empty is the same as unset");
        assert!(!load(Some("false")));
        assert!(load(Some("true")));
        assert!(load(Some("1")));
    }

    #[test]
    fn test_surreal_chunk_store_is_rejected_with_the_reindex_path() {
        let mut map = HashMap::new();
        map.insert("DATABASE_URL", "postgres://user:pass@localhost/db");
        map.insert("OPENROUTER_API_KEY", "test-key");
        map.insert("KB_CHUNK_STORE", "surreal");

        let err = Config::from_lookup(|k| map.get(k).copied().map(str::to_string)).unwrap_err();
        let message = err.to_string();
        assert!(message.contains("KB_CHUNK_STORE"), "{message}");
        assert!(message.contains("SurrealDB was removed"), "{message}");
        assert!(message.contains("kb-server reindex"), "{message}");

        // Empty and "qdrant" are both fine; Qdrant is the only store either way.
        for value in ["", "qdrant", "QDRANT"] {
            let mut map = map.clone();
            map.insert("KB_CHUNK_STORE", value);
            Config::from_lookup(|k| map.get(k).copied().map(str::to_string))
                .unwrap_or_else(|err| panic!("KB_CHUNK_STORE={value:?} was rejected: {err}"));
        }
    }

    #[test]
    fn test_missing_api_key_fails() {
        let mut map = HashMap::new();
        map.insert("DATABASE_URL", "postgres://user:pass@localhost/db");

        let err = Config::from_lookup(|k| map.get(k).copied().map(str::to_string)).unwrap_err();
        assert!(err.to_string().contains("OPENROUTER_API_KEY"));
    }

    #[test]
    fn test_config_reads_every_documented_variable_by_name() {
        let mut map = HashMap::new();
        map.insert("DATABASE_URL", "postgres://user:pass@localhost/custom_pg");
        map.insert(
            "KB_EMBEDDING_BASE_URL",
            "https://api.custom.ai/v1/embeddings",
        );
        map.insert("KB_EMBEDDING_API_KEY", "custom-embed-key");
        map.insert("KB_EMBEDDING_MODEL", "custom-model-v2");
        map.insert("KB_EMBEDDING_DIM", "1536");
        map.insert("PORT", "9099");
        map.insert("KB_DEFAULT_MAX_CHUNKS", "12");
        map.insert("KB_NEIGHBOR_WINDOW", "3");
        map.insert("KB_RERANK_INITIAL_K", "30");
        map.insert("KB_RERANK_FINAL_K", "7");
        map.insert("KB_RERANK_MAX_K", "16");
        map.insert("KB_FIGURE_MAX_PER_ANSWER", "6");
        map.insert("KB_HYBRID_BM25_ENABLED", "false");
        map.insert("KB_QUERY_EXPANSION_ENABLED", "true");
        map.insert("KB_QUERY_EXPANSION_MODEL", "custom/expander");
        map.insert("KB_QUERY_EXPANSION_PARAPHRASES", "2");
        map.insert("KB_VECTOR_KNN", "true");
        map.insert("KB_RERANK_ENABLED", "true");
        map.insert("KB_RERANK_PROVIDER", "tei");
        map.insert("KB_RERANK_BASE_URL", "http://tei.local:80");
        map.insert("KB_RERANK_MODEL", "BAAI/custom");
        map.insert("KB_RERANK_API_KEY", "unused-for-tei");
        map.insert("KB_EMBEDDING_QUERY_PREFIX", "query: ");
        map.insert("KB_EMBEDDING_PASSAGE_PREFIX", "passage: ");
        map.insert("S3_ENDPOINT", "http://s3.local:9000");
        map.insert("S3_REGION", "ap-southeast-1");
        map.insert("S3_BUCKET", "custom-bucket");
        map.insert("S3_ACCESS_KEY_ID", "custom-key");
        map.insert("S3_SECRET_ACCESS_KEY", "custom-secret");
        map.insert("S3_ENABLE_PATH_STYLE", "1");
        map.insert("KB_EXTRACT_PRIMARY", "mineru");
        map.insert("KB_EXTRACT_FALLBACK", "unpdf");
        map.insert("KB_EXTRACT_SMART_FALLBACK", "openai/gpt-4.1-nano");
        map.insert("KB_EXTRACT_MINERU_BASE_URL", "http://mineru.local:8100");
        map.insert("KB_MINERU_API_KEY", "mineru-key");
        map.insert("KB_MISTRAL_OCR_KEY", "mistral-key");
        map.insert("KB_OCR_MODE", "full");
        map.insert("KB_OCR_SCAN_AREA", "0.8");
        map.insert("KB_OCR_SCAN_TEXT", "20");
        map.insert("KB_OCR_BATCH", "6");
        map.insert("KB_OCR_MAX_PAGES", "120");
        map.insert("KB_OCR_BREAKER", "4");
        map.insert("KB_OCR_BREAKER_COOLDOWN_S", "30");
        map.insert("KB_LAYOUT_EXTRACTOR_ORDER", "mistral,sidecar");
        map.insert("OCR_FALLBACK_MODEL", "custom-ocr-model");
        map.insert("KB_WORKER_ENABLED", "false");
        map.insert("KB_INGEST_CONCURRENCY", "4");
        map.insert("KB_INGEST_POLL_MS", "1500");
        map.insert("KB_INGEST_STALE_MS", "900000");
        map.insert("KB_INGEST_MAX_ATTEMPTS", "5");
        map.insert("KB_INGEST_RECLAIM_MS", "30000");
        map.insert("KB_INGEST_REAP_DAYS", "3");
        map.insert("KB_INGEST_REAP_MS", "600000");
        map.insert("KB_VERSION", "9.9.9");
        map.insert("ENTITY_EXTRACTION_LLM_MODEL", "custom/entity-model");
        map.insert("ENTITY_EXTRACTION_LLM_BASE_URL", "http://llm.local/v1");
        map.insert("ENTITY_EXTRACTION_CONCURRENCY", "3");

        let cfg = Config::from_lookup(|k| map.get(k).copied().map(str::to_string))
            .expect("config should load");
        assert_eq!(
            cfg.pg.database_url,
            "postgres://user:pass@localhost/custom_pg"
        );
        assert_eq!(cfg.embedder.base_url, "https://api.custom.ai/v1/embeddings");
        assert_eq!(cfg.embedder.api_key.as_deref(), Some("custom-embed-key"));
        assert_eq!(cfg.embedder.model, "custom-model-v2");
        assert_eq!(cfg.embedder.dimension, 1536);
        assert_eq!(cfg.bind_addr, "0.0.0.0:9099");
        assert_eq!(cfg.engine.max_chunks, 12);
        assert_eq!(cfg.engine.neighbour_window, 3);
        assert_eq!(cfg.engine.candidate_pool_size, 30);
        assert_eq!(cfg.engine.rerank_final_k, 7);
        assert_eq!(cfg.engine.rerank_max_k, 16);
        assert!((cfg.engine.min_similarity - 0.30).abs() < 1e-4);
        assert_eq!(cfg.engine.figure_limit, 6);
        assert!(!cfg.engine.hybrid_bm25_enabled);
        assert!(cfg.engine.expansion_enabled);
        assert_eq!(cfg.engine.expansion_paraphrases, 2);
        assert_eq!(cfg.expansion.model, "custom/expander");
        assert_eq!(cfg.embedder.query_prefix, "query: ");
        assert_eq!(cfg.embedder.passage_prefix, "passage: ");
        assert_eq!(cfg.s3.endpoint, "http://s3.local:9000");
        assert_eq!(cfg.s3.region, "ap-southeast-1");
        assert_eq!(cfg.s3.bucket, "custom-bucket");
        assert_eq!(cfg.s3.access_key_id, "custom-key");
        assert!(cfg.s3.force_path_style);
        assert_eq!(cfg.extract.primary, "mineru");
        assert_eq!(cfg.extract.fallback, "unpdf");
        assert_eq!(cfg.extract.smart_fallback, "openai/gpt-4.1-nano");
        assert_eq!(cfg.extract.mineru_base_url, "http://mineru.local:8100");
        assert_eq!(cfg.extract.mineru_api_key, "mineru-key");
        assert_eq!(cfg.extract.mistral_ocr_key, "mistral-key");
        assert_eq!(
            cfg.extract.ocr_mode,
            kb_extract::config::OcrMode::Full,
            "KB_OCR_MODE is read in kb-server's config, like every other OCR var"
        );
        assert!((cfg.extract.ocr_scan_area - 0.8).abs() < 1e-6);
        assert_eq!(cfg.extract.ocr_scan_text, 20);
        assert_eq!(cfg.extract.ocr_batch, 6);
        assert_eq!(cfg.extract.ocr_max_pages, 120);
        assert_eq!(cfg.extract.ocr_breaker, 4);
        assert_eq!(cfg.extract.ocr_breaker_cooldown.as_secs(), 30);
        assert_eq!(
            cfg.extract.layout_extractor_order,
            vec!["mistral", "sidecar"]
        );
        assert_eq!(cfg.extract.ocr_fallback_model, "custom-ocr-model");
        assert_eq!(cfg.version, "9.9.9");
        assert!(!cfg.worker.enabled);
        assert_eq!(cfg.worker.job_workers, 4);
        assert_eq!(cfg.worker.poll_ms, 1500);
        assert_eq!(cfg.worker.stale_ms, 900_000);
        assert_eq!(cfg.worker.max_attempts, 5);
        assert_eq!(cfg.worker.reclaim_ms, 30_000);
        assert_eq!(cfg.worker.reap_days, 3);
        assert_eq!(cfg.worker.reap_ms, 600_000);
        assert_eq!(cfg.entity.model, "custom/entity-model");
        assert_eq!(cfg.entity.base_url, "http://llm.local/v1");
        assert_eq!(cfg.entity.concurrency, 3);
        let worker_settings = cfg.worker.ingest_settings();
        assert_eq!(worker_settings.poll_interval, Duration::from_millis(1500));
        assert_eq!(worker_settings.stale_after, Duration::from_millis(900_000));
        assert_eq!(worker_settings.max_attempts, 5);
        assert_eq!(
            worker_settings.reclaim_interval,
            Duration::from_millis(30_000)
        );

        match &cfg.reranker {
            RerankerConfig::Tei { base_url, model } => {
                assert_eq!(base_url, "http://tei.local:80");
                assert_eq!(model, "BAAI/custom");
            }
            other => panic!("expected TEI reranker, got {other:?}"),
        }
    }

    #[test]
    fn test_defaults_match_typescript_config() {
        let mut map = HashMap::new();
        map.insert("DATABASE_URL", "postgres://u:p@localhost/db");
        map.insert("OPENROUTER_API_KEY", "test-key");
        let cfg = Config::from_lookup(|k| map.get(k).copied().map(str::to_string))
            .expect("config should load");
        assert_eq!(cfg.engine.max_chunks, 8);
        assert_eq!(cfg.engine.neighbour_window, 1);
        assert_eq!(cfg.engine.candidate_pool_size, 20);
        assert_eq!(cfg.engine.rerank_final_k, 5);
        assert_eq!(cfg.engine.rerank_max_k, 10);
        assert_eq!(cfg.engine.figure_limit, 3);
        assert!(cfg.engine.hybrid_bm25_enabled);
        assert!(!cfg.engine.expansion_enabled);
        assert_eq!(cfg.engine.expansion_paraphrases, 3);
        assert!(matches!(cfg.reranker, RerankerConfig::Disabled));
        // Worker defaults match `src/lib/ingest/worker.ts`.
        assert!(cfg.worker.enabled);
        // The worker runs several documents at once (`ING-6`); the alias
        // `KB_INGEST_CONCURRENCY` still sets it.
        assert_eq!(cfg.worker.job_workers, 6);
        assert_eq!(cfg.worker.poll_ms, 3000);
        assert_eq!(cfg.worker.stale_ms, 300_000);
        assert_eq!(cfg.worker.max_attempts, 3);
        assert_eq!(cfg.worker.reclaim_ms, 60_000);
        assert_eq!(cfg.worker.reap_days, 7);
        assert_eq!(cfg.worker.reap_ms, 3_600_000);
        assert_eq!(cfg.version, "dev");
        // Object storage defaults match the Bun adapter.
        assert_eq!(cfg.s3.endpoint, "http://localhost:9000");
        assert_eq!(cfg.s3.region, "us-east-1");
        assert_eq!(cfg.s3.bucket, "rantai-kb");
        assert_eq!(cfg.s3.access_key_id, "");
        assert!(cfg.s3.force_path_style);
    }

    #[test]
    fn test_worker_knobs_keep_the_typescript_floors() {
        let mut map = HashMap::new();
        map.insert("DATABASE_URL", "postgres://u:p@localhost/db");
        map.insert("OPENROUTER_API_KEY", "test-key");
        // Values below the floor are raised, exactly like `Math.max`.
        map.insert("KB_INGEST_CONCURRENCY", "0");
        map.insert("KB_INGEST_POLL_MS", "10");
        map.insert("KB_INGEST_STALE_MS", "1000");
        map.insert("KB_INGEST_MAX_ATTEMPTS", "0");
        map.insert("KB_INGEST_RECLAIM_MS", "1");
        let cfg = Config::from_lookup(|k| map.get(k).copied().map(str::to_string))
            .expect("config should load");
        assert_eq!(cfg.worker.job_workers, 1);
        assert_eq!(cfg.worker.poll_ms, 500);
        assert_eq!(cfg.worker.stale_ms, 60_000);
        assert_eq!(cfg.worker.max_attempts, 1);
        assert_eq!(cfg.worker.reclaim_ms, 15_000);
        // Only the exact string "false" disables the worker.
        map.insert("KB_WORKER_ENABLED", "false");
        let cfg = Config::from_lookup(|k| map.get(k).copied().map(str::to_string))
            .expect("config should load");
        assert!(!cfg.worker.enabled);
        map.insert("KB_WORKER_ENABLED", "0");
        let cfg = Config::from_lookup(|k| map.get(k).copied().map(str::to_string))
            .expect("config should load");
        assert!(cfg.worker.enabled);
    }

    #[test]
    fn test_the_job_workers_name_wins_over_the_alias() {
        let mut map = HashMap::new();
        map.insert("DATABASE_URL", "postgres://u:p@localhost/db");
        map.insert("OPENROUTER_API_KEY", "test-key");
        // The alias is still accepted.
        map.insert("KB_INGEST_CONCURRENCY", "3");
        let cfg = Config::from_lookup(|k| map.get(k).copied().map(str::to_string))
            .expect("config should load");
        assert_eq!(cfg.worker.job_workers, 3);

        // The new name wins when both are set.
        map.insert("KB_JOB_WORKERS", "8");
        let cfg = Config::from_lookup(|k| map.get(k).copied().map(str::to_string))
            .expect("config should load");
        assert_eq!(cfg.worker.job_workers, 8);
    }

    #[test]
    fn test_the_seats_are_read_and_validated() {
        let mut map = HashMap::new();
        map.insert("DATABASE_URL", "postgres://u:p@localhost/db");
        map.insert("OPENROUTER_API_KEY", "test-key");
        let cfg = Config::from_lookup(|k| map.get(k).copied().map(str::to_string))
            .expect("config should load");
        // The default: two extractions, four embeddings, two writes.
        assert_eq!(cfg.worker.seats.extract, 2);
        assert_eq!(cfg.worker.seats.embed, 4);
        assert_eq!(cfg.worker.seats.store, 2);

        map.insert("KB_SEATS", "extract=1,embed=8,store=3");
        let cfg = Config::from_lookup(|k| map.get(k).copied().map(str::to_string))
            .expect("config should load");
        assert_eq!(cfg.worker.seats.extract, 1);
        assert_eq!(cfg.worker.seats.embed, 8);
        assert_eq!(cfg.worker.seats.store, 3);

        // A stage with no seats never runs: that is a startup error.
        map.insert("KB_SEATS", "extract=0");
        let err = Config::from_lookup(|k| map.get(k).copied().map(str::to_string))
            .expect_err("a stage with no seats is refused")
            .to_string();
        assert!(err.contains("KB_SEATS"), "{err}");
        assert!(err.contains("extract"), "{err}");

        // An unknown stage name is refused too, and the message says which
        // stages exist.
        map.insert("KB_SEATS", "extract=1,ocr=2");
        let err = Config::from_lookup(|k| map.get(k).copied().map(str::to_string))
            .expect_err("an unknown stage is refused")
            .to_string();
        assert!(err.contains("KB_SEATS"), "{err}");
        assert!(err.contains("ocr"), "{err}");

        // A malformed entry is refused as well.
        map.insert("KB_SEATS", "extract");
        assert!(Config::from_lookup(|k| map.get(k).copied().map(str::to_string)).is_err());
        map.insert("KB_SEATS", "extract=two");
        assert!(Config::from_lookup(|k| map.get(k).copied().map(str::to_string)).is_err());
    }

    #[test]
    fn test_cache_dir_is_off_by_default_and_scopes_the_embedding_fingerprint() {
        let mut map = HashMap::new();
        map.insert("DATABASE_URL", "postgres://u:p@localhost/db");
        map.insert("OPENROUTER_API_KEY", "test-key");
        let cfg = Config::from_lookup(|k| map.get(k).copied().map(str::to_string))
            .expect("config should load");
        assert_eq!(cfg.cache, None);

        map.insert("KB_CACHE_DIR", "/var/cache/kb");
        map.insert("KB_EMBEDDING_CACHE_TAG", "q8");
        let cfg = Config::from_lookup(|k| map.get(k).copied().map(str::to_string))
            .expect("config should load");
        let cache = cfg.cache.expect("cache configured");
        assert_eq!(cache.dir, std::path::PathBuf::from("/var/cache/kb"));
        let a = cfg.embedder.cache_fingerprint(&cache.embedding_tag);
        let b = cfg.embedder.cache_fingerprint("");
        assert_ne!(a, b, "the tag must change the fingerprint");
        assert!(a.contains("dim=4096"));
        assert!(!cfg.embedder.send_input_type, "input_type is opt-in");

        // Voyage's input_type changes the vector, so it changes the key.
        map.insert("KB_EMBEDDING_INPUT_TYPE", "true");
        let cfg = Config::from_lookup(|k| map.get(k).copied().map(str::to_string))
            .expect("config should load");
        assert!(cfg.embedder.send_input_type);
        assert_ne!(cfg.embedder.cache_fingerprint(&cache.embedding_tag), a);
        map.remove("KB_EMBEDDING_INPUT_TYPE");

        // An extraction fingerprint never carries a secret.
        let mut extract = cfg.extract.clone();
        extract.mistral_ocr_key = "sk-secret-value".into();
        let fp = extract.cache_fingerprint();
        assert!(!fp.contains("sk-secret-value"));
        assert_ne!(fp, cfg.extract.cache_fingerprint(), "key presence matters");
    }

    /// The disk cache must key only the prefixes the inner embedder applies:
    /// an out-of-band `input_type` (or OmniEmbed) leaves the text alone.
    #[test]
    fn effective_prefixes_are_empty_when_the_instruction_is_out_of_band() {
        let mut map = HashMap::new();
        map.insert("DATABASE_URL", "postgres://u:p@localhost/db".into());
        map.insert("OPENROUTER_API_KEY", "test-key".into());
        map.insert("KB_EMBEDDING_QUERY_PREFIX", "query: ".into());
        map.insert("KB_EMBEDDING_PASSAGE_PREFIX", "passage: ".into());
        let cfg = Config::from_lookup(|k| map.get(k).cloned()).expect("config");
        assert_eq!(cfg.embedder.effective_prefixes(), ("query: ", "passage: "));

        map.insert("KB_EMBEDDING_INPUT_TYPE", "true".into());
        let cfg = Config::from_lookup(|k| map.get(k).cloned()).expect("config");
        assert_eq!(cfg.embedder.effective_prefixes(), ("", ""));

        map.remove("KB_EMBEDDING_INPUT_TYPE");
        map.insert("KB_EMBEDDING_FORMAT", "omniembed".into());
        let cfg = Config::from_lookup(|k| map.get(k).cloned()).expect("config");
        assert_eq!(cfg.embedder.effective_prefixes(), ("", ""));
    }

    #[test]
    fn test_embedder_timeout_and_concurrency_are_tunable() {
        let mut map = HashMap::new();
        map.insert("DATABASE_URL", "postgres://u:p@localhost/db");
        map.insert("OPENROUTER_API_KEY", "test-key");
        let cfg = Config::from_lookup(|k| map.get(k).copied().map(str::to_string))
            .expect("config should load");
        assert_eq!(cfg.embedder.request_timeout, Duration::from_secs(15));
        assert_eq!(cfg.embedder.embed_concurrency, 4);
        map.insert("KB_EMBED_CONCURRENCY", "6");
        let cfg = Config::from_lookup(|k| map.get(k).copied().map(str::to_string))
            .expect("config should load");
        assert_eq!(cfg.embedder.embed_concurrency, 6, "Bun's name is honoured");
        map.insert("KB_EMBEDDING_TIMEOUT_MS", "120000");
        map.insert("KB_EMBEDDING_CONCURRENCY", "1");
        let cfg = Config::from_lookup(|k| map.get(k).copied().map(str::to_string))
            .expect("config should load");
        assert_eq!(cfg.embedder.request_timeout, Duration::from_secs(120));
        assert_eq!(cfg.embedder.embed_concurrency, 1);
        // A timeout too short to ever succeed is raised to 1 s.
        map.insert("KB_EMBEDDING_TIMEOUT_MS", "5");
        let cfg = Config::from_lookup(|k| map.get(k).copied().map(str::to_string))
            .expect("config should load");
        assert_eq!(cfg.embedder.request_timeout, Duration::from_secs(1));
    }

    #[test]
    fn test_path_style_can_be_disabled() {
        let mut map = HashMap::new();
        map.insert("DATABASE_URL", "postgres://u:p@localhost/db");
        map.insert("OPENROUTER_API_KEY", "test-key");
        map.insert("S3_ENABLE_PATH_STYLE", "0");
        let cfg = Config::from_lookup(|k| map.get(k).copied().map(str::to_string))
            .expect("config should load");
        assert!(!cfg.s3.force_path_style);
    }

    #[test]
    fn test_non_integer_setting_fails_with_name() {
        let mut map = HashMap::new();
        map.insert("DATABASE_URL", "postgres://u:p@localhost/db");
        map.insert("OPENROUTER_API_KEY", "test-key");
        map.insert("KB_DEFAULT_MAX_CHUNKS", "many");
        let err = Config::from_lookup(|k| map.get(k).copied().map(str::to_string)).unwrap_err();
        assert!(err.to_string().contains("KB_DEFAULT_MAX_CHUNKS"));
    }

    fn page_arm_map() -> HashMap<&'static str, &'static str> {
        let mut map = HashMap::new();
        map.insert("DATABASE_URL", "postgres://u:p@localhost/db");
        map.insert("OPENROUTER_API_KEY", "test-key");
        map.insert("KB_CHUNK_STORE", "qdrant");
        map.insert("KB_PAGE_EMBEDDING_MODEL", "Qwen/Qwen3-VL-Embedding-2B");
        map
    }

    fn page_format(map: &HashMap<&'static str, &'static str>) -> kb_inference::PageEmbedFormat {
        let cfg = Config::from_lookup(|k| map.get(k).copied().map(str::to_string))
            .expect("config should load");
        cfg.pages.expect("page arm configured").embedder.format
    }

    #[test]
    fn test_page_embedding_format_defaults_to_openrouter_and_reads_vllm() {
        let mut map = page_arm_map();
        assert_eq!(page_format(&map), kb_inference::PageEmbedFormat::OpenRouter);
        map.insert("KB_PAGE_EMBEDDING_FORMAT", "openrouter");
        assert_eq!(page_format(&map), kb_inference::PageEmbedFormat::OpenRouter);
        map.insert("KB_PAGE_EMBEDDING_FORMAT", "vllm");
        assert_eq!(
            page_format(&map),
            kb_inference::PageEmbedFormat::VllmChat,
            "the local vLLM shape is selected by name"
        );
        map.insert("KB_PAGE_EMBEDDING_FORMAT", "omniembed");
        assert_eq!(
            page_format(&map),
            kb_inference::PageEmbedFormat::OmniEmbed,
            "one model for text and pages is vLLM's /v2/embed"
        );
    }

    #[test]
    fn test_chunking_and_embedding_cap_default_to_today_and_are_tunable() {
        let mut map = HashMap::new();
        map.insert("DATABASE_URL", "postgres://u:p@localhost/db");
        map.insert("OPENROUTER_API_KEY", "test-key");
        let load = |map: &HashMap<&'static str, &'static str>| {
            Config::from_lookup(|k| map.get(k).copied().map(str::to_string))
                .expect("config should load")
                .worker
                .ingest_settings()
        };
        let s = load(&map);
        assert_eq!(
            format!("{:?}", s.chunking),
            format!("{:?}", kb_engine::INGEST_CHUNKING),
            "defaults unchanged"
        );
        assert_eq!(s.embedding_max_chars, 0);
        assert!(
            s.contextual_headers,
            "the headers are on unless an operator turns them off"
        );
        map.insert("KB_CHUNK_SIZE", "1200");
        map.insert("KB_CHUNK_OVERLAP", "0");
        map.insert("KB_EMBEDDING_MAX_CHARS", "512");
        map.insert("KB_CONTEXTUAL_HEADERS", "false");
        let s = load(&map);
        assert_eq!(s.chunking.max_chunk_size, Some(1200));
        assert_eq!(s.chunking.overlap_size, Some(0));
        assert_eq!(s.embedding_max_chars, 512);
        assert!(!s.contextual_headers, "an explicit false is honoured");
    }

    #[test]
    fn test_page_concurrency_defaults_to_16_hosted_and_4_on_vllm() {
        let concurrency = |map: &HashMap<&'static str, &'static str>| {
            Config::from_lookup(|k| map.get(k).copied().map(str::to_string))
                .expect("config should load")
                .pages
                .expect("page arm configured")
                .embedder
                .concurrency
        };
        let mut map = page_arm_map();
        assert_eq!(concurrency(&map), 16);
        map.insert("KB_PAGE_EMBEDDING_FORMAT", "vllm");
        assert_eq!(concurrency(&map), 4, "a local GPU is shared with chat");
        map.insert("KB_PAGE_EMBEDDING_CONCURRENCY", "8");
        assert_eq!(concurrency(&map), 8, "an explicit value wins");
    }

    #[test]
    fn test_unknown_page_embedding_format_names_the_variable() {
        let mut map = page_arm_map();
        map.insert("KB_PAGE_EMBEDDING_FORMAT", "chat");
        let err = Config::from_lookup(|k| map.get(k).copied().map(str::to_string)).unwrap_err();
        assert!(
            err.to_string().contains("KB_PAGE_EMBEDDING_FORMAT"),
            "{err}"
        );
    }

    fn page_vision(map: &HashMap<&'static str, &'static str>) -> Option<PageVisionSettings> {
        let cfg = Config::from_lookup(|k| map.get(k).copied().map(str::to_string))
            .expect("config should load");
        cfg.pages.expect("page arm configured").vision
    }

    #[test]
    fn test_page_vision_rerank_is_off_until_a_model_is_named() {
        let map = page_arm_map();
        assert!(page_vision(&map).is_none());
    }

    #[test]
    fn test_page_vision_rerank_defaults() {
        let mut map = page_arm_map();
        map.insert("KB_PAGE_VISION_RERANK_MODEL", "qwen/qwen3.7-flash");
        let vision = page_vision(&map).expect("vision rerank configured");
        assert_eq!(vision.scorer.model, "qwen/qwen3.7-flash");
        assert_eq!(
            vision.scorer.base_url,
            kb_inference::DEFAULT_VISION_BASE_URL
        );
        // The OpenRouter key the server already holds is the default.
        assert_eq!(vision.scorer.api_key.as_deref(), Some("test-key"));
        assert!(!vision.scorer.no_reasoning);
        assert_eq!(vision.scorer.request_timeout, Duration::from_millis(8_000));
        assert_eq!(
            vision.config,
            kb_engine::PageVisionRerankConfig {
                depth: 20,
                weight: 0.6,
                rrf_k: 5,
                timeout: Duration::from_millis(8_000),
            }
        );
    }

    #[test]
    fn test_page_vision_rerank_overrides() {
        let mut map = page_arm_map();
        map.insert("KB_PAGE_VISION_RERANK_MODEL", "qwen/qwen3.7-flash");
        map.insert(
            "KB_PAGE_VISION_RERANK_BASE_URL",
            "http://127.0.0.1:8000/v1/chat/completions",
        );
        map.insert("KB_PAGE_VISION_RERANK_API_KEY", "vision-key");
        map.insert("KB_PAGE_VISION_RERANK_DEPTH", "10");
        map.insert("KB_PAGE_VISION_RERANK_TIMEOUT_MS", "3000");
        map.insert("KB_PAGE_VISION_RERANK_WEIGHT", "0.5");
        map.insert("KB_PAGE_VISION_RERANK_K", "3");
        map.insert("KB_PAGE_VISION_RERANK_NO_REASONING", "1");
        let vision = page_vision(&map).expect("vision rerank configured");
        assert_eq!(
            vision.scorer.base_url,
            "http://127.0.0.1:8000/v1/chat/completions"
        );
        assert_eq!(vision.scorer.api_key.as_deref(), Some("vision-key"));
        assert!(vision.scorer.no_reasoning);
        assert_eq!(vision.scorer.request_timeout, Duration::from_millis(3_000));
        assert_eq!(
            vision.config,
            kb_engine::PageVisionRerankConfig {
                depth: 10,
                weight: 0.5,
                rrf_k: 3,
                timeout: Duration::from_millis(3_000),
            }
        );
    }

    /// The vision stage has no images to read without the page arm, so it
    /// stays off even when its model is named.
    #[test]
    fn test_page_vision_rerank_needs_the_page_arm() {
        let mut map = HashMap::new();
        map.insert("DATABASE_URL", "postgres://u:p@localhost/db");
        map.insert("OPENROUTER_API_KEY", "test-key");
        map.insert("KB_PAGE_VISION_RERANK_MODEL", "qwen/qwen3.7-flash");
        let cfg = Config::from_lookup(|k| map.get(k).copied().map(str::to_string))
            .expect("config should load");
        assert!(cfg.pages.is_none());
    }

    // --- KB_TIER presets (`docs/kb-tiers.md`) -------------------------------

    fn tier_map() -> HashMap<&'static str, &'static str> {
        let mut map = HashMap::new();
        map.insert("DATABASE_URL", "postgres://u:p@localhost/db");
        map
    }

    fn resolved(map: &HashMap<&'static str, &'static str>) -> Config {
        Config::from_lookup(|k| map.get(k).copied().map(str::to_string)).expect("config loads")
    }

    /// The Qwen3 instruction the repo already uses (`docs/local-models.md`).
    const QWEN3_INSTRUCTION: &str =
        "Instruct: Given a question, retrieve passages that answer it\nQuery: ";

    #[test]
    fn test_unset_tier_resolves_exactly_like_todays_config() {
        let mut map = tier_map();
        map.insert("OPENROUTER_API_KEY", "test-key");
        let cfg = resolved(&map);
        assert!(cfg.tier.is_none(), "no preset without KB_TIER");

        // Today's defaults, one per role the preset touches. A preset that
        // leaked in without `KB_TIER` would move at least one of these.
        assert_eq!(cfg.embedder.model, "qwen/qwen3-embedding-8b");
        assert_eq!(cfg.embedder.dimension, 4096);
        assert_eq!(
            cfg.embedder.base_url,
            "https://openrouter.ai/api/v1/embeddings"
        );
        assert!(!cfg.embedder.send_input_type);
        assert_eq!(cfg.embedder.query_prefix, "");
        assert_eq!(cfg.embedder.batch_size, 32);
        assert_eq!(cfg.embedder.embed_concurrency, 4);
        assert_eq!(cfg.embedder.request_timeout, Duration::from_secs(15));
        assert!(matches!(cfg.reranker, RerankerConfig::Disabled));
        assert_eq!(cfg.engine.rerank_candidate_limit, 0);
        assert_eq!(cfg.worker.job_workers, 6);
        assert!(cfg.worker.entity_extraction_enabled);
        assert!(cfg.pages.is_none());

        // The whole struct, against the same environment with every one of
        // those values written out explicitly: still identical.
        let mut explicit = map.clone();
        explicit.insert("KB_EMBEDDING_MODEL", "qwen/qwen3-embedding-8b");
        explicit.insert("KB_EMBEDDING_DIM", "4096");
        explicit.insert(
            "KB_EMBEDDING_BASE_URL",
            "https://openrouter.ai/api/v1/embeddings",
        );
        explicit.insert("KB_EMBEDDING_INPUT_TYPE", "false");
        explicit.insert("KB_EMBEDDING_QUERY_PREFIX", "");
        explicit.insert("KB_EMBEDDING_BATCH_SIZE", "32");
        explicit.insert("KB_EMBEDDING_CONCURRENCY", "4");
        explicit.insert("KB_EMBEDDING_TIMEOUT_MS", "15000");
        explicit.insert("KB_RERANK_ENABLED", "false");
        explicit.insert("KB_RERANK_CANDIDATE_LIMIT", "0");
        explicit.insert("KB_INGEST_CONCURRENCY", "6");
        explicit.insert("KB_ENTITY_EXTRACTION_ENABLED", "true");
        assert_eq!(
            format!("{cfg:#?}"),
            format!("{:#?}", resolved(&explicit)),
            "unset tier must resolve exactly like today's explicit settings"
        );
    }

    /// `DEP-6`, the default since 0.6.0: the GPU tiers resolve to one
    /// embedder for text and pages and Qwen3-Reranker-0.6B — in the config the
    /// server runs with, not only in the logged plan (0.5.0 logged one stack
    /// and ran the other).
    #[test]
    fn test_gpu_tiers_default_to_one_embedder() {
        for tier in ["desk", "studio", "station"] {
            let mut map = tier_map();
            map.insert("KB_TIER", tier);
            let cfg = resolved(&map);
            assert_eq!(
                cfg.embedder.model, "nvidia/Nemotron-3.5-Embed-1B-BF16",
                "{tier}"
            );
            assert_eq!(cfg.embedder.dimension, 2048, "{tier}");
            assert_eq!(
                cfg.embedder.base_url, "http://127.0.0.1:8081/v2/embed",
                "{tier}"
            );
            assert_eq!(
                cfg.embedder.query_prefix, "",
                "{tier}: no client-side prefix"
            );
            let pages = cfg.pages.as_ref().expect("page arm on, Desk included");
            assert_eq!(pages.embedder.model, "nvidia/Nemotron-3.5-Embed-1B-BF16");
            assert_eq!(pages.embedder.dimension, 2048);
            match &cfg.reranker {
                RerankerConfig::Cohere {
                    model, endpoint, ..
                } => {
                    assert_eq!(model, "Qwen/Qwen3-Reranker-0.6B");
                    assert_eq!(endpoint.as_deref(), Some("http://127.0.0.1:8082/v1/rerank"));
                }
                other => panic!("{tier}: wrong reranker {other:?}"),
            }
        }
    }

    /// A 0.5.0 env file (two-stack profile, no `KB_EMBEDDERS`) stops the boot.
    #[test]
    fn test_an_old_two_stack_env_file_stops_the_boot() {
        let mut map = tier_map();
        map.insert("KB_TIER", "desk");
        map.insert("COMPOSE_PROFILES", "desk,desk-ocr,desk-vision,desk-two");
        let err = Config::from_lookup(|k| map.get(k).copied().map(str::to_string))
            .expect_err("must choose a stack")
            .to_string();
        assert!(err.contains("KB_EMBEDDERS"), "{err}");
    }

    #[test]
    fn test_each_tier_fills_its_role_defaults() {
        // (tier, embedding concurrency, chunk-rerank candidates, page arm on)
        let rows = [
            ("lite", 1u32, None, false),
            ("desk", 2, Some(10u32), false),
            ("studio", 4, Some(20), true),
            ("station", 8, Some(30), true),
            ("cloud", 4, Some(20), true),
        ];
        for (tier, concurrency, candidates, page_arm) in rows {
            let mut map = tier_map();
            if tier == "cloud" {
                map.insert("OPENROUTER_API_KEY", "test-key");
            }
            map.insert("KB_TIER", tier);
            // The 0.3-0.5 stack; the default (one embedder) has its own test.
            map.insert("KB_EMBEDDERS", "two");
            let cfg = resolved(&map);
            let plan = cfg.tier.as_ref().expect("tier plan recorded");
            assert_eq!(plan.tier.as_str(), tier);
            assert!(!plan.filled.is_empty(), "{tier} filled nothing");

            let dim = if tier == "lite" { 384 } else { 1024 };
            assert_eq!(cfg.embedder.dimension, dim, "{tier}");
            assert_eq!(cfg.embedder.embed_concurrency, concurrency, "{tier}");
            assert_eq!(
                cfg.engine.rerank_candidate_limit,
                candidates.unwrap_or(0),
                "{tier}"
            );
            assert_eq!(cfg.pages.is_some(), page_arm, "{tier}");

            if tier == "cloud" {
                assert_eq!(cfg.embedder.model, "voyageai/voyage-multimodal-3.5");
                assert!(cfg.embedder.send_input_type, "voyage wants input_type");
                let pages = cfg.pages.as_ref().expect("cloud page arm");
                assert_eq!(pages.embedder.model, "voyageai/voyage-multimodal-3.5");
                assert_eq!(pages.embedder.dimension, 1024);
                assert!(pages.arm.rerank.is_some(), "cloud page rerank on");
                match &cfg.reranker {
                    RerankerConfig::Cohere {
                        model,
                        api_key,
                        endpoint,
                    } => {
                        assert_eq!(model, "voyageai/rerank-2.5");
                        assert_eq!(api_key, "test-key", "one OpenRouter key");
                        assert_eq!(
                            endpoint.as_deref(),
                            Some("https://openrouter.ai/api/v1/rerank")
                        );
                    }
                    other => panic!("cloud reranker should be cohere-shaped, got {other:?}"),
                }
            } else {
                if tier == "lite" {
                    assert_eq!(cfg.embedder.model, "intfloat/multilingual-e5-small");
                    assert_eq!(cfg.embedder.query_prefix, "query: ");
                    assert_eq!(cfg.embedder.passage_prefix, "passage: ");
                } else {
                    assert_eq!(cfg.embedder.model, "Qwen/Qwen3-Embedding-0.6B");
                    assert_eq!(cfg.embedder.query_prefix, QWEN3_INSTRUCTION);
                }
                assert_eq!(cfg.embedder.base_url, "http://127.0.0.1:8081/v1/embeddings");
                assert_eq!(cfg.embedder.request_timeout, Duration::from_secs(120));
                assert!(
                    cfg.embedder.api_key.is_none(),
                    "{tier} must not need a paid key"
                );
                if tier == "lite" {
                    assert!(matches!(cfg.reranker, RerankerConfig::Disabled));
                    assert_eq!(cfg.embedder.batch_size, 16);
                    // Lite runs two documents at a time (`ING-6`).
                    assert_eq!(cfg.worker.job_workers, 2);
                } else {
                    assert_eq!(cfg.embedder.batch_size, 32);
                    // The other tiers leave the worker width to the default.
                    assert_eq!(cfg.worker.job_workers, 6);
                    match (tier, &cfg.reranker) {
                        ("desk", RerankerConfig::Tei { base_url, model }) => {
                            assert_eq!(base_url, "http://127.0.0.1:8082");
                            assert_eq!(model, "BAAI/bge-reranker-v2-m3");
                        }
                        ("studio" | "station", RerankerConfig::Vllm { base_url, model }) => {
                            assert_eq!(base_url, "http://127.0.0.1:8082");
                            let size = if tier == "studio" { "2B" } else { "8B" };
                            assert_eq!(model, &format!("Qwen/Qwen3-VL-Reranker-{size}"));
                        }
                        (_, other) => panic!("{tier} has the wrong reranker: {other:?}"),
                    }
                    if let Some(pages) = cfg.pages.as_ref() {
                        let (model, dim) = if tier == "studio" {
                            ("Qwen/Qwen3-VL-Embedding-2B", 2048)
                        } else {
                            ("Qwen/Qwen3-VL-Embedding-8B", 4096)
                        };
                        assert_eq!(pages.embedder.model, model);
                        assert_eq!(pages.embedder.dimension, dim);
                        assert_eq!(
                            pages.embedder.format,
                            kb_inference::PageEmbedFormat::VllmChat
                        );
                        assert_eq!(
                            pages.embedder.base_url,
                            "http://127.0.0.1:8084/v1/embeddings"
                        );
                        assert!(
                            pages.embedder.api_key.is_none(),
                            "{tier}: no key to local vLLM"
                        );
                        assert!(pages.arm.rerank.is_none(), "{tier}: page rerank off");
                    }
                    assert_eq!(
                        cfg.extract.ocr_base_url,
                        "http://127.0.0.1:8083/v1/chat/completions"
                    );
                    assert_eq!(cfg.extract.ocr_model, "xiaomi-research/Xiaomi-OCR-0");
                    assert_eq!(
                        cfg.extract.ocr_recipe,
                        kb_extract::config::OcrRecipe::Xiaomi
                    );
                    assert_eq!(
                        cfg.extract.ocr_max_tokens, 12288,
                        "{tier}: the recipe's budget"
                    );
                }
                // Paid per document and read by no search arm: off everywhere.
                assert!(!cfg.worker.entity_extraction_enabled, "{tier}");
            }

            // Every variable the plan reports was really unset by the operator.
            assert!(
                plan.filled.iter().all(|(name, _)| !map.contains_key(name)),
                "{tier} claims to have filled an explicit variable"
            );
        }
    }

    /// R3: the two documented examples, measured on the resolved config.
    #[test]
    fn test_egress_is_the_cloud_host_and_nothing_for_local_tiers() {
        let mut cloud = tier_map();
        cloud.insert("OPENROUTER_API_KEY", "test-key");
        cloud.insert("KB_TIER", "cloud");
        assert_eq!(resolved(&cloud).egress_hosts(), vec!["openrouter.ai"]);

        for tier in ["lite", "lite-en"] {
            let mut map = tier_map();
            map.insert("KB_TIER", tier);
            assert!(
                resolved(&map).egress_hosts().is_empty(),
                "{tier} sent content off host"
            );
        }
    }

    /// A local tier that points one role at a hosted endpoint reports it, so the
    /// answer follows the resolved config rather than the tier name.
    #[test]
    fn test_local_tier_with_a_hosted_role_reports_the_host() {
        let mut map = tier_map();
        map.insert("KB_TIER", "lite");
        map.insert("KB_RERANK_ENABLED", "true");
        map.insert("KB_RERANK_PROVIDER", "vllm");
        map.insert("KB_RERANK_BASE_URL", "https://rerank.example.com");
        assert_eq!(resolved(&map).egress_hosts(), vec!["rerank.example.com"]);
    }

    /// The OCR endpoint is content egress like any other role: local stays
    /// local, and a hosted one is reported so a caller can refuse.
    #[test]
    fn test_the_ocr_endpoint_is_classified_as_egress() {
        let mut local = tier_map();
        local.insert("KB_TIER", "lite");
        local.insert(
            "KB_OCR_BASE_URL",
            "http://127.0.0.1:8000/v1/chat/completions",
        );
        assert!(
            resolved(&local).egress_hosts().is_empty(),
            "a loopback OCR endpoint sends nothing off host"
        );

        let mut hosted = tier_map();
        hosted.insert("KB_TIER", "lite");
        hosted.insert(
            "KB_OCR_BASE_URL",
            "https://ocr.example.com/v1/chat/completions",
        );
        assert_eq!(resolved(&hosted).egress_hosts(), vec!["ocr.example.com"]);
    }

    #[test]
    fn test_an_explicit_variable_overrides_the_tier_preset() {
        let mut map = tier_map();
        map.insert("KB_TIER", "lite");
        map.insert("KB_EMBEDDING_MODEL", "operator/model");
        map.insert("KB_EMBED_CONCURRENCY", "6");
        map.insert("KB_INGEST_CONCURRENCY", "3");
        // Present but empty: explicit, so the preset does not fill it and the
        // setting's own default applies.
        map.insert("KB_ENTITY_EXTRACTION_ENABLED", "");
        let cfg = resolved(&map);

        assert_eq!(cfg.embedder.model, "operator/model");
        assert_eq!(cfg.embedder.embed_concurrency, 6);
        assert_eq!(cfg.worker.job_workers, 3);
        assert!(
            cfg.worker.entity_extraction_enabled,
            "an empty explicit value suppresses the preset"
        );
        let plan = cfg.tier.as_ref().expect("tier plan");
        for overridden in [
            "KB_EMBEDDING_MODEL",
            "KB_EMBED_CONCURRENCY",
            "KB_INGEST_CONCURRENCY",
            "KB_ENTITY_EXTRACTION_ENABLED",
        ] {
            assert!(
                !plan.filled.iter().any(|(name, _)| *name == overridden),
                "{overridden} was set explicitly and must not be reported as filled"
            );
        }
        // Values the operator did not touch still come from the tier.
        assert_eq!(cfg.embedder.dimension, 384);
        assert!(
            plan.filled
                .iter()
                .any(|(name, _)| *name == "KB_EMBEDDING_DIM")
        );
    }

    #[test]
    fn test_cloud_without_an_openrouter_key_names_the_tier_and_the_variable() {
        let mut map = tier_map();
        map.insert("KB_TIER", "cloud");
        let err = Config::from_lookup(|k| map.get(k).copied().map(str::to_string)).unwrap_err();
        let message = err.to_string();
        assert!(message.contains("cloud"), "{message}");
        assert!(message.contains("OPENROUTER_API_KEY"), "{message}");
    }

    #[test]
    fn test_unknown_tier_is_an_error_listing_the_valid_values() {
        let mut map = tier_map();
        map.insert("OPENROUTER_API_KEY", "test-key");
        map.insert("KB_TIER", "workstation");
        let err = Config::from_lookup(|k| map.get(k).copied().map(str::to_string)).unwrap_err();
        let message = err.to_string();
        assert!(message.contains("KB_TIER"), "{message}");
        assert!(message.contains("workstation"), "{message}");
        for valid in ["lite", "lite-en", "desk", "studio", "station", "cloud"] {
            assert!(message.contains(valid), "{message} omits {valid}");
        }
    }

    #[test]
    fn test_the_tier_log_line_keeps_secrets_out() {
        let mut map = tier_map();
        map.insert("KB_TIER", "cloud");
        map.insert("OPENROUTER_API_KEY", "sk-or-secret-value");
        let cfg = resolved(&map);
        let plan = cfg.tier.as_ref().expect("tier plan");
        let line = plan
            .filled
            .iter()
            .map(|(name, value)| format!("{name}={value}"))
            .collect::<Vec<_>>()
            .join(", ");
        assert!(!line.contains("sk-or-secret-value"), "{line}");
    }

    fn page_caption(map: &HashMap<&'static str, &'static str>) -> Option<PageCaptionSettings> {
        let cfg = Config::from_lookup(|k| map.get(k).copied().map(str::to_string))
            .expect("config should load");
        cfg.pages.expect("page arm configured").caption
    }

    #[test]
    fn test_page_caption_is_off_until_a_model_is_named() {
        let map = page_arm_map();
        assert!(page_caption(&map).is_none());
    }

    #[test]
    fn test_page_caption_defaults() {
        let mut map = page_arm_map();
        map.insert("KB_PAGE_CAPTION_MODEL", "qwen/qwen3.7-flash");
        let caption = page_caption(&map).expect("caption configured");
        assert_eq!(caption.describer.model, "qwen/qwen3.7-flash");
        assert_eq!(
            caption.describer.base_url,
            kb_inference::DEFAULT_PAGE_CAPTION_BASE_URL
        );
        // The OpenRouter key the server already holds is the default.
        assert_eq!(caption.describer.api_key.as_deref(), Some("test-key"));
        assert!(!caption.describer.no_reasoning);
        assert_eq!(caption.describer.max_tokens, 300);
        assert_eq!(
            caption.describer.request_timeout,
            Duration::from_millis(30_000)
        );
        assert_eq!(caption.config, kb_engine::PageCaptionConfig::default());
        assert_eq!(
            caption.config,
            kb_engine::PageCaptionConfig {
                concurrency: 8,
                timeout: Duration::from_millis(30_000),
                rerank_text: true,
                text_chunks: true,
            }
        );
    }

    #[test]
    fn test_page_caption_overrides() {
        let mut map = page_arm_map();
        map.insert("KB_PAGE_CAPTION_MODEL", "qwen/qwen3.7-flash");
        map.insert(
            "KB_PAGE_CAPTION_BASE_URL",
            "http://127.0.0.1:8000/v1/chat/completions",
        );
        map.insert("KB_PAGE_CAPTION_API_KEY", "caption-key");
        map.insert("KB_PAGE_CAPTION_CONCURRENCY", "3");
        map.insert("KB_PAGE_CAPTION_TIMEOUT_MS", "4000");
        map.insert("KB_PAGE_CAPTION_MAX_TOKENS", "120");
        map.insert("KB_PAGE_CAPTION_NO_REASONING", "1");
        map.insert("KB_PAGE_CAPTION_TEXT_CHUNKS", "false");
        let caption = page_caption(&map).expect("caption configured");
        assert_eq!(
            caption.describer.base_url,
            "http://127.0.0.1:8000/v1/chat/completions"
        );
        assert_eq!(caption.describer.api_key.as_deref(), Some("caption-key"));
        assert!(caption.describer.no_reasoning);
        assert_eq!(caption.describer.max_tokens, 120);
        assert_eq!(
            caption.describer.request_timeout,
            Duration::from_millis(4_000)
        );
        assert_eq!(
            caption.config,
            kb_engine::PageCaptionConfig {
                concurrency: 3,
                timeout: Duration::from_millis(4_000),
                rerank_text: true,
                text_chunks: false,
            }
        );
    }

    /// Describing pages whose descriptions nothing reads would be a paid call
    /// with no effect: both uses off means the stage stays off.
    #[test]
    fn test_page_caption_with_both_uses_off_stays_off() {
        let mut map = page_arm_map();
        map.insert("KB_PAGE_CAPTION_MODEL", "qwen/qwen3.7-flash");
        map.insert("KB_PAGE_CAPTION_TEXT_CHUNKS", "false");
        map.insert("KB_PAGE_CAPTION_RERANK_TEXT", "false");
        assert!(page_caption(&map).is_none());
    }

    /// Without rendered pages there is nothing to describe.
    #[test]
    fn test_page_caption_needs_the_page_arm() {
        let mut map = HashMap::new();
        map.insert("DATABASE_URL", "postgres://u:p@localhost/db");
        map.insert("OPENROUTER_API_KEY", "test-key");
        map.insert("KB_PAGE_CAPTION_MODEL", "qwen/qwen3.7-flash");
        let cfg = Config::from_lookup(|k| map.get(k).copied().map(str::to_string))
            .expect("config should load");
        assert!(cfg.pages.is_none());
    }
}
