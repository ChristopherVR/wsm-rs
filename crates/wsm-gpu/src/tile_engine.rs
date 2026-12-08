use rayon::prelude::*;
use serde::{Deserialize, Serialize};
use wsm_proto::{PixelFormat, SurfaceTile};

/// Host or guest RGBA8/BGRA8 framebuffer backing a seamless macOS window.
#[derive(Debug, Clone)]
pub struct FramebufferSurface {
    pub width: u32,
    pub height: u32,
    pub format: PixelFormat,
    pub pixels: Vec<u8>,
    pub tile_hashes: Vec<u32>,
    pub tile_size: u32,
}

impl FramebufferSurface {
    pub fn new(width: u32, height: u32, format: PixelFormat, tile_size: u32) -> Self {
        let tile_size = tile_size.max(16);
        let tiles_x = width.div_ceil(tile_size) as usize;
        let tiles_y = height.div_ceil(tile_size) as usize;
        Self {
            width,
            height,
            format,
            pixels: vec![0u8; (width as usize) * (height as usize) * 4],
            tile_hashes: vec![0u32; tiles_x * tiles_y],
            tile_size,
        }
    }

    pub fn resize(&mut self, width: u32, height: u32) {
        if self.width == width && self.height == height {
            return;
        }
        self.width = width;
        self.height = height;
        self.pixels.resize((width as usize) * (height as usize) * 4, 0);
        let tiles_x = width.div_ceil(self.tile_size) as usize;
        let tiles_y = height.div_ceil(self.tile_size) as usize;
        self.tile_hashes = vec![0u32; tiles_x * tiles_y];
    }

    /// Apply a batch of incoming dirty tiles onto this surface.
    pub fn apply_tiles(&mut self, tiles: &[SurfaceTile]) {
        let stride = (self.width as usize) * 4;
        for tile in tiles {
            let start_x = (tile.tile_x * self.tile_size) as usize;
            let start_y = (tile.tile_y * self.tile_size) as usize;
            let copy_w = (tile.width as usize).min(self.width as usize - start_x.min(self.width as usize));
            let copy_h = (tile.height as usize).min(self.height as usize - start_y.min(self.height as usize));
            let tile_row_bytes = (tile.width as usize) * 4;
            let copy_bytes = copy_w * 4;

            for row in 0..copy_h {
                let dst_offset = (start_y + row) * stride + start_x * 4;
                let src_offset = row * tile_row_bytes;
                if src_offset + copy_bytes <= tile.pixels.len()
                    && dst_offset + copy_bytes <= self.pixels.len()
                {
                    self.pixels[dst_offset..dst_offset + copy_bytes]
                        .copy_from_slice(&tile.pixels[src_offset..src_offset + copy_bytes]);
                }
            }
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct DirtyTileDiffStats {
    pub total_tiles: usize,
    pub dirty_tiles: usize,
    pub raw_frame_bytes: usize,
    pub dirty_payload_bytes: usize,
    pub bandwidth_reduction_pct: f64,
}

/// Multi-threaded 64x64 tile diffing & compositing engine powered by a dedicated `rayon` pool.
pub struct TileCompositorEngine {
    pool: rayon::ThreadPool,
    tile_size: u32,
}

impl TileCompositorEngine {
    pub fn new(worker_threads: usize, tile_size: u32) -> Self {
        let pool = rayon::ThreadPoolBuilder::new()
            .num_threads(worker_threads.max(1))
            .thread_name(|idx| format!("wsm-tile-{idx}"))
            .build()
            .expect("failed to build tile compositor thread pool");
        Self {
            pool,
            tile_size: tile_size.max(16),
        }
    }

    /// Compare `new_pixels` against `prev_hashes` in parallel across all tile worker threads,
    /// returning only changed tiles and updated hashes.
    pub fn diff_dirty_tiles(
        &self,
        width: u32,
        height: u32,
        new_pixels: &[u8],
        prev_hashes: &mut Vec<u32>,
        force_full_frame: bool,
    ) -> (Vec<SurfaceTile>, DirtyTileDiffStats) {
        let ts = self.tile_size;
        let tiles_x = width.div_ceil(ts);
        let tiles_y = height.div_ceil(ts);
        let total_tiles = (tiles_x * tiles_y) as usize;
        if prev_hashes.len() != total_tiles {
            *prev_hashes = vec![0u32; total_tiles];
        }

        let stride = (width as usize) * 4;
        let prev_snapshot: &[u32] = prev_hashes.as_slice();

        let results: Vec<(u32, Option<SurfaceTile>)> = self.pool.install(|| {
            (0..total_tiles)
                .into_par_iter()
                .map(|idx| {
                    let tx = (idx as u32) % tiles_x;
                    let ty = (idx as u32) / tiles_x;
                    let start_x = tx * ts;
                    let start_y = ty * ts;
                    let tile_w = ts.min(width - start_x);
                    let tile_h = ts.min(height - start_y);
                    let row_bytes = (tile_w as usize) * 4;

                    let mut hasher = crc32fast::Hasher::new();
                    for row in 0..tile_h {
                        let offset = ((start_y + row) as usize) * stride + (start_x as usize) * 4;
                        hasher.update(&new_pixels[offset..offset + row_bytes]);
                    }
                    let hash = hasher.finalize();

                    if !force_full_frame && hash == prev_snapshot[idx] && hash != 0 {
                        (hash, None)
                    } else {
                        let mut tile_buf = Vec::with_capacity(row_bytes * tile_h as usize);
                        for row in 0..tile_h {
                            let offset =
                                ((start_y + row) as usize) * stride + (start_x as usize) * 4;
                            tile_buf.extend_from_slice(&new_pixels[offset..offset + row_bytes]);
                        }
                        (
                            hash,
                            Some(SurfaceTile {
                                tile_x: tx,
                                tile_y: ty,
                                width: tile_w,
                                height: tile_h,
                                pixels: tile_buf,
                            }),
                        )
                    }
                })
                .collect()
        });

        let mut dirty_tiles = Vec::new();
        let mut dirty_bytes = 0usize;
        for (idx, (hash, maybe_tile)) in results.into_iter().enumerate() {
            prev_hashes[idx] = hash;
            if let Some(tile) = maybe_tile {
                dirty_bytes += tile.pixels.len();
                dirty_tiles.push(tile);
            }
        }

        let raw_bytes = new_pixels.len();
        let reduction = if raw_bytes > 0 {
            (1.0 - (dirty_bytes as f64 / raw_bytes as f64)) * 100.0
        } else {
            0.0
        };

        let stats = DirtyTileDiffStats {
            total_tiles,
            dirty_tiles: dirty_tiles.len(),
            raw_frame_bytes: raw_bytes,
            dirty_payload_bytes: dirty_bytes,
            bandwidth_reduction_pct: reduction,
        };
        (dirty_tiles, stats)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parallel_tile_diff_only_emits_changed_tiles() {
        let engine = TileCompositorEngine::new(4, 64);
        let w = 256u32;
        let h = 256u32;
        let mut frame = vec![0x20u8; (w * h * 4) as usize];
        let mut hashes = Vec::new();

        // First frame: all 16 tiles dirty
        let (tiles1, stats1) = engine.diff_dirty_tiles(w, h, &frame, &mut hashes, true);
        assert_eq!(tiles1.len(), 16);
        assert_eq!(stats1.total_tiles, 16);

        // Mutate a single pixel inside tile (0, 0)
        frame[0] = 0xFF;
        let (tiles2, stats2) = engine.diff_dirty_tiles(w, h, &frame, &mut hashes, false);
        assert_eq!(tiles2.len(), 1);
        assert_eq!(tiles2[0].tile_x, 0);
        assert_eq!(tiles2[0].tile_y, 0);
        assert!(stats2.bandwidth_reduction_pct > 90.0);

        // Apply dirty tile onto a surface and verify pixel parity
        let mut surface = FramebufferSurface::new(w, h, PixelFormat::Bgra8Unorm, 64);
        surface.apply_tiles(&tiles1);
        surface.apply_tiles(&tiles2);
        assert_eq!(surface.pixels[0], 0xFF);
        assert_eq!(surface.pixels[4], 0x20);
    }
}
