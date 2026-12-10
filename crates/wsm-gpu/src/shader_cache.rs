use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Instant;

use dashmap::DashMap;
use rayon::prelude::*;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use wsm_proto::ShaderStage;

use crate::msl_to_spirv::{MslTranslateError, SpirvModule, translate_msl_to_spirv};

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ShaderCacheStats {
    pub entries: usize,
    pub hits: u64,
    pub misses: u64,
    pub total_compile_time_us: u64,
}

/// Concurrent SHA-256 content-addressed Metal->SPIR-V shader cache with dedicated
/// `rayon` parallel compilation pool.
pub struct ShaderCache {
    entries: DashMap<[u8; 32], Arc<SpirvModule>>,
    cache_dir: Option<PathBuf>,
    max_entries: usize,
    pool: rayon::ThreadPool,
    hits: AtomicU64,
    misses: AtomicU64,
    total_compile_time_us: AtomicU64,
}

impl ShaderCache {
    pub fn new(worker_threads: usize, max_entries: usize, cache_dir: Option<PathBuf>) -> Self {
        let pool = rayon::ThreadPoolBuilder::new()
            .num_threads(worker_threads.max(1))
            .thread_name(|idx| format!("wsm-shader-{idx}"))
            .build()
            .expect("failed to build shader worker thread pool");

        Self {
            entries: DashMap::new(),
            cache_dir,
            max_entries: max_entries.max(64),
            pool,
            hits: AtomicU64::new(0),
            misses: AtomicU64::new(0),
            total_compile_time_us: AtomicU64::new(0),
        }
    }

    pub fn fingerprint(stage: ShaderStage, entry_point: &str, msl_source: &str) -> [u8; 32] {
        let mut hasher = Sha256::new();
        hasher.update([stage as u8]);
        hasher.update(entry_point.as_bytes());
        hasher.update(b"\0");
        hasher.update(msl_source.as_bytes());
        hasher.finalize().into()
    }

    /// Translate or fetch a cached SPIR-V module. Returns `(module, cache_hit, elapsed_us)`.
    pub fn get_or_compile(
        &self,
        stage: ShaderStage,
        entry_point: &str,
        msl_source: &str,
    ) -> CompileResult {
        let key = Self::fingerprint(stage, entry_point, msl_source);
        if let Some(existing) = self.entries.get(&key) {
            self.hits.fetch_add(1, Ordering::Relaxed);
            return Ok((Arc::clone(existing.value()), true, 0));
        }

        let start = Instant::now();
        let compiled = Arc::new(translate_msl_to_spirv(stage, entry_point, msl_source)?);
        let elapsed_us = start.elapsed().as_micros() as u64;

        self.misses.fetch_add(1, Ordering::Relaxed);
        self.total_compile_time_us
            .fetch_add(elapsed_us, Ordering::Relaxed);

        if self.entries.len() < self.max_entries {
            self.entries.insert(key, Arc::clone(&compiled));
        }

        if let Some(dir) = &self.cache_dir {
            let _ = std::fs::create_dir_all(dir);
            let filename = format!("{:02x}{:02x}{:02x}{:02x}.spv", key[0], key[1], key[2], key[3]);
            let _ = std::fs::write(dir.join(filename), compiled.as_bytes());
        }

        Ok((compiled, false, elapsed_us))
    }

    /// Compile a batch of Metal shaders in parallel across the dedicated shader thread pool.
    pub fn compile_batch_parallel(
        &self,
        shaders: &[(ShaderStage, String, String)],
    ) -> Vec<CompileResult> {
        self.pool.install(|| {
            shaders
                .par_iter()
                .map(|(stage, entry, src)| self.get_or_compile(*stage, entry, src))
                .collect()
        })
    }

    pub fn stats(&self) -> ShaderCacheStats {
        ShaderCacheStats {
            entries: self.entries.len(),
            hits: self.hits.load(Ordering::Relaxed),
            misses: self.misses.load(Ordering::Relaxed),
            total_compile_time_us: self.total_compile_time_us.load(Ordering::Relaxed),
        }
    }
}

/// One shader compile: the module, whether it came from the cache, and the compile time in microseconds.
pub type CompileResult = Result<(Arc<SpirvModule>, bool, u64), MslTranslateError>;
