use super::{BinaryImageCacheKey, CachedPixelDiff, CachedSvgRaster};
use crate::kitty::{CellPixelSize, PixelDiffSummary, PreparedPng};
use crate::mermaid::MermaidTheme;
use std::collections::HashSet;
use std::sync::mpsc;

#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub(super) enum GraphicsJobId {
    SvgRaster {
        key: BinaryImageCacheKey,
        after: bool,
        target_max_px: (u32, u32),
    },
    PixelDiff {
        key: BinaryImageCacheKey,
        target_max_px: (u32, u32),
    },
    RasterResize {
        key: BinaryImageCacheKey,
        hash: [u8; 32],
        cols: u16,
        rows: u16,
    },
    MermaidDiagram {
        content_hash: [u8; 32],
        theme_hash: u64,
        target_max_px: (u32, u32),
    },
}

pub(super) enum GraphicsRequest {
    SvgRaster {
        id: GraphicsJobId,
        key: BinaryImageCacheKey,
        after: bool,
        target_max_px: (u32, u32),
        svg_bytes: Vec<u8>,
    },
    PixelDiff {
        id: GraphicsJobId,
        key: BinaryImageCacheKey,
        target_max_px: (u32, u32),
        is_svg: bool,
        old_bytes: Vec<u8>,
        new_bytes: Vec<u8>,
    },
    RasterResize {
        id: GraphicsJobId,
        key: BinaryImageCacheKey,
        hash: [u8; 32],
        cols: u16,
        rows: u16,
        cell_px: CellPixelSize,
        source_bytes: Vec<u8>,
    },
    MermaidDiagram {
        id: GraphicsJobId,
        content_hash: [u8; 32],
        theme_hash: u64,
        target_max_px: (u32, u32),
        source: String,
        theme: MermaidTheme,
        custom_command: Option<Vec<String>>,
    },
}

pub(super) struct GraphicsResponse {
    pub(super) id: GraphicsJobId,
    pub(super) key: Option<BinaryImageCacheKey>,
    pub(super) payload: GraphicsPayload,
}

pub(super) enum GraphicsPayload {
    SvgRaster {
        after: bool,
        cached: CachedSvgRaster,
    },
    PixelDiff {
        cached: CachedPixelDiff,
    },
    RasterResize {
        hash: [u8; 32],
        cols: u16,
        rows: u16,
        result: Result<PreparedPng, String>,
    },
    MermaidDiagram {
        content_hash: [u8; 32],
        theme_hash: u64,
        target_max_px: (u32, u32),
        result: Result<(PreparedPng, [u8; 32]), String>,
    },
}

#[derive(Default)]
pub(super) struct GraphicsWorker {
    tx: Option<mpsc::Sender<GraphicsRequest>>,
    rx: Option<mpsc::Receiver<GraphicsResponse>>,
    in_flight: HashSet<GraphicsJobId>,
}

impl GraphicsWorker {
    pub(super) fn disabled() -> Self {
        Self::default()
    }

    pub(super) fn start() -> Self {
        let (req_tx, req_rx) = mpsc::channel::<GraphicsRequest>();
        let (resp_tx, resp_rx) = mpsc::channel::<GraphicsResponse>();
        std::thread::spawn(move || {
            while let Ok(first) = req_rx.recv() {
                // Coalesce bursty requests (e.g. rapid resize/scroll) by keeping the newest
                // request per variant kind while still answering distinct jobs.
                let mut batch = vec![first];
                while let Ok(more) = req_rx.try_recv() {
                    batch.push(more);
                }
                for req in batch {
                    let resp = run_request(req);
                    if resp_tx.send(resp).is_err() {
                        return;
                    }
                }
            }
        });
        Self {
            tx: Some(req_tx),
            rx: Some(resp_rx),
            in_flight: HashSet::new(),
        }
    }

    pub(super) fn is_enabled(&self) -> bool {
        self.tx.is_some()
    }

    pub(super) fn is_loading(&self) -> bool {
        !self.in_flight.is_empty()
    }

    pub(super) fn enqueue(&mut self, id: GraphicsJobId, req: GraphicsRequest) -> bool {
        let Some(tx) = &self.tx else {
            return false;
        };
        if self.in_flight.contains(&id) {
            return true;
        }
        if tx.send(req).is_ok() {
            self.in_flight.insert(id);
            true
        } else {
            false
        }
    }

    pub(super) fn drain_responses(&mut self) -> Vec<GraphicsResponse> {
        let mut out = Vec::new();
        let Some(rx) = &self.rx else {
            return out;
        };
        while let Ok(resp) = rx.try_recv() {
            self.in_flight.remove(&resp.id);
            out.push(resp);
        }
        out
    }
}

fn run_request(req: GraphicsRequest) -> GraphicsResponse {
    match req {
        GraphicsRequest::SvgRaster {
            id,
            key,
            after,
            target_max_px,
            svg_bytes,
        } => {
            let result = crate::kitty::rasterize_svg_to_png(&svg_bytes, target_max_px)
                .map(|p| {
                    let hash = crate::kitty::hash_bytes(&p.png_bytes);
                    (p, hash)
                })
                .map_err(|e| e.to_string());
            GraphicsResponse {
                id,
                key: Some(key),
                payload: GraphicsPayload::SvgRaster {
                    after,
                    cached: CachedSvgRaster {
                        target_max_px,
                        result,
                    },
                },
            }
        }
        GraphicsRequest::PixelDiff {
            id,
            key,
            target_max_px,
            is_svg,
            old_bytes,
            new_bytes,
        } => {
            let result: Result<(PixelDiffSummary, [u8; 32]), String> = if is_svg {
                match (
                    crate::kitty::rasterize_svg_to_png(&old_bytes, target_max_px)
                        .map_err(|e| e.to_string()),
                    crate::kitty::rasterize_svg_to_png(&new_bytes, target_max_px)
                        .map_err(|e| e.to_string()),
                ) {
                    (Ok(old_p), Ok(new_p)) => crate::kitty::build_pixel_diff_png(
                        &old_p.png_bytes,
                        &new_p.png_bytes,
                        target_max_px,
                    )
                    .map(|s| {
                        let hash = crate::kitty::hash_bytes(&s.png_bytes);
                        (s, hash)
                    })
                    .map_err(|e| e.to_string()),
                    (Err(e), _) | (_, Err(e)) => Err(e),
                }
            } else {
                crate::kitty::build_pixel_diff_png(&old_bytes, &new_bytes, target_max_px)
                    .map(|s| {
                        let hash = crate::kitty::hash_bytes(&s.png_bytes);
                        (s, hash)
                    })
                    .map_err(|e| e.to_string())
            };
            GraphicsResponse {
                id,
                key: Some(key),
                payload: GraphicsPayload::PixelDiff {
                    cached: CachedPixelDiff {
                        target_max_px,
                        result,
                    },
                },
            }
        }
        GraphicsRequest::RasterResize {
            id,
            key,
            hash,
            cols,
            rows,
            cell_px,
            source_bytes,
        } => {
            let result = crate::kitty::prepare_display_png(&source_bytes, cols, rows, cell_px)
                .map_err(|e| e.to_string());
            GraphicsResponse {
                id,
                key: Some(key),
                payload: GraphicsPayload::RasterResize {
                    hash,
                    cols,
                    rows,
                    result,
                },
            }
        }
        GraphicsRequest::MermaidDiagram {
            id,
            content_hash,
            theme_hash,
            target_max_px,
            source,
            theme,
            custom_command,
        } => {
            let result = crate::mermaid::render_mermaid_to_png(
                &source,
                &theme,
                target_max_px,
                custom_command.as_deref(),
            )
            .map(|p| {
                let hash = crate::kitty::hash_bytes(&p.png_bytes);
                (p, hash)
            })
            .map_err(|e| e.to_string());
            GraphicsResponse {
                id,
                key: None,
                payload: GraphicsPayload::MermaidDiagram {
                    content_hash,
                    theme_hash,
                    target_max_px,
                    result,
                },
            }
        }
    }
}
