use std::path::PathBuf;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{mpsc, Arc};

use windows::Win32::System::Com::{CoInitializeEx, CoUninitialize, COINIT_APARTMENTTHREADED};

use crate::folder_size_service::FolderSizeService;

use super::cache::{CacheKey, PreviewCache};
use super::{
    load_csv_page_preview, load_file_preview_with_service, load_office_fallback_preview,
    load_pdf_page_preview, load_text_page_preview, load_xlsx_page_preview, FilePreviewData,
    ViewMode,
};

static PREVIEW_GEN: AtomicU64 = AtomicU64::new(0);

pub fn next_preview_gen() -> u64 {
    PREVIEW_GEN.fetch_add(1, Ordering::SeqCst) + 1
}

pub fn current_preview_gen() -> u64 {
    PREVIEW_GEN.load(Ordering::SeqCst)
}

enum WorkerJob {
    LoadFile {
        gen: u64,
        path: PathBuf,
    },
    LoadPdfPage {
        gen: u64,
        path: PathBuf,
        page_index: u32,
    },
    LoadTextPage {
        gen: u64,
        path: PathBuf,
        page_index: u32,
    },
    LoadCsvPage {
        gen: u64,
        path: PathBuf,
        page_index: u32,
    },
    LoadXlsxPage {
        gen: u64,
        path: PathBuf,
        page_index: u32,
    },
    LoadOfficeFallback {
        gen: u64,
        path: PathBuf,
    },
}

#[derive(Clone)]
pub struct PreviewWorker {
    tx: mpsc::Sender<WorkerJob>,
}

impl PreviewWorker {
    pub fn start<F>(size_service: Arc<FolderSizeService>, on_ready: F) -> Self
    where
        F: Fn(u64, FilePreviewData) + Send + Sync + 'static,
    {
        let (tx, rx) = mpsc::channel::<WorkerJob>();
        std::thread::Builder::new()
            .name("ExplorerTags-QuickLookWorker".to_string())
            .spawn(move || {
                // SAFETY: Однократная инициализация STA COM на выделенном рабочем потоке.
                unsafe {
                    let _ = CoInitializeEx(None, COINIT_APARTMENTTHREADED);
                }
                let mut cache = PreviewCache::new();

                while let Ok(first_job) = rx.recv() {
                    // Пропускаем устаревшие задания, если пользователь быстро листает стрелками
                    let mut job = first_job;
                    while let Ok(newer) = rx.try_recv() {
                        job = newer;
                    }

                    match job {
                        WorkerJob::LoadFile { gen, path } => {
                            if gen != current_preview_gen() {
                                continue;
                            }

                            let is_dir = path.is_dir();
                            let cache_key = if is_dir {
                                None
                            } else {
                                CacheKey::from_path(&path, 0)
                            };

                            let preview = if let Some(ref key) = cache_key {
                                if let Some(hit) = cache.get_cloned(key) {
                                    hit
                                } else {
                                    let loaded =
                                        load_file_preview_with_service(&path, Some(&size_service));
                                    if loaded.view_mode != ViewMode::NativeHost
                                        && loaded.view_mode != ViewMode::Folder
                                    {
                                        cache.insert(key.clone(), loaded.clone());
                                    }
                                    loaded
                                }
                            } else {
                                load_file_preview_with_service(&path, Some(&size_service))
                            };

                            if gen == current_preview_gen() {
                                on_ready(gen, preview);
                            }
                        }
                        WorkerJob::LoadPdfPage {
                            gen,
                            path,
                            page_index,
                        } => {
                            if gen != current_preview_gen() {
                                continue;
                            }
                            let cache_key = CacheKey::from_path(&path, page_index);
                            let preview = if let Some(ref key) = cache_key {
                                if let Some(hit) = cache.get_cloned(key) {
                                    Some(hit)
                                } else {
                                    let loaded = load_pdf_page_preview(&path, page_index);
                                    if let Some(ref p) = loaded {
                                        cache.insert(key.clone(), p.clone());
                                    }
                                    loaded
                                }
                            } else {
                                load_pdf_page_preview(&path, page_index)
                            };

                            if let Some(p) = preview {
                                if gen == current_preview_gen() {
                                    on_ready(gen, p);
                                }
                            }
                        }
                        WorkerJob::LoadTextPage {
                            gen,
                            path,
                            page_index,
                        } => {
                            if gen != current_preview_gen() {
                                continue;
                            }
                            let cache_key = CacheKey::from_path(&path, page_index);
                            let preview = if let Some(ref key) = cache_key {
                                if let Some(hit) = cache.get_cloned(key) {
                                    Some(hit)
                                } else {
                                    let loaded = load_text_page_preview(&path, page_index as usize);
                                    if let Some(ref p) = loaded {
                                        cache.insert(key.clone(), p.clone());
                                    }
                                    loaded
                                }
                            } else {
                                load_text_page_preview(&path, page_index as usize)
                            };
                            if let Some(p) = preview {
                                if gen == current_preview_gen() {
                                    on_ready(gen, p);
                                }
                            }
                        }
                        WorkerJob::LoadCsvPage {
                            gen,
                            path,
                            page_index,
                        } => {
                            if gen != current_preview_gen() {
                                continue;
                            }
                            let cache_key = CacheKey::from_path(&path, page_index);
                            let preview = if let Some(ref key) = cache_key {
                                if let Some(hit) = cache.get_cloned(key) {
                                    Some(hit)
                                } else {
                                    let loaded = load_csv_page_preview(&path, page_index as usize);
                                    if let Some(ref p) = loaded {
                                        cache.insert(key.clone(), p.clone());
                                    }
                                    loaded
                                }
                            } else {
                                load_csv_page_preview(&path, page_index as usize)
                            };
                            if let Some(p) = preview {
                                if gen == current_preview_gen() {
                                    on_ready(gen, p);
                                }
                            }
                        }
                        WorkerJob::LoadXlsxPage {
                            gen,
                            path,
                            page_index,
                        } => {
                            if gen != current_preview_gen() {
                                continue;
                            }
                            let cache_key = CacheKey::from_path(&path, page_index);
                            let preview = if let Some(ref key) = cache_key {
                                if let Some(hit) = cache.get_cloned(key) {
                                    Some(hit)
                                } else {
                                    let loaded = load_xlsx_page_preview(&path, page_index as usize);
                                    if let Some(ref p) = loaded {
                                        cache.insert(key.clone(), p.clone());
                                    }
                                    loaded
                                }
                            } else {
                                load_xlsx_page_preview(&path, page_index as usize)
                            };
                            if let Some(p) = preview {
                                if gen == current_preview_gen() {
                                    on_ready(gen, p);
                                }
                            }
                        }
                        WorkerJob::LoadOfficeFallback { gen, path } => {
                            if gen != current_preview_gen() {
                                continue;
                            }
                            let preview = load_office_fallback_preview(&path);
                            if gen == current_preview_gen() {
                                on_ready(gen, preview);
                            }
                        }
                    }
                }

                // SAFETY: Парное завершение COM при остановке рабочего потока.
                unsafe {
                    CoUninitialize();
                }
            })
            .ok();

        Self { tx }
    }

    pub fn request_file(&self, gen: u64, path: PathBuf) {
        let _ = self.tx.send(WorkerJob::LoadFile { gen, path });
    }

    pub fn request_pdf_page(&self, gen: u64, path: PathBuf, page_index: u32) {
        let _ = self.tx.send(WorkerJob::LoadPdfPage {
            gen,
            path,
            page_index,
        });
    }

    pub fn request_text_page(&self, gen: u64, path: PathBuf, page_index: u32) {
        let _ = self.tx.send(WorkerJob::LoadTextPage {
            gen,
            path,
            page_index,
        });
    }

    pub fn request_csv_page(&self, gen: u64, path: PathBuf, page_index: u32) {
        let _ = self.tx.send(WorkerJob::LoadCsvPage {
            gen,
            path,
            page_index,
        });
    }

    pub fn request_xlsx_page(&self, gen: u64, path: PathBuf, page_index: u32) {
        let _ = self.tx.send(WorkerJob::LoadXlsxPage {
            gen,
            path,
            page_index,
        });
    }

    pub fn request_office_fallback(&self, gen: u64, path: PathBuf) {
        let _ = self.tx.send(WorkerJob::LoadOfficeFallback { gen, path });
    }
}
