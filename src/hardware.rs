//! Hardware detection, adaptive optimization profiles, and SIMD pixel/image kernels.
//!
//! Automatically inspects CPU architecture, core counts, SIMD capabilities
//! (ARM64 NEON, x86_64 AVX-512, AVX2+FMA, SSE4.1), system RAM, and GPU/VRAM
//! (Apple Silicon Unified Memory / Neural Engine vs. discrete NVIDIA/AMD/Intel GPU)
//! to compute an optimal execution plan for `pdf-inspector` and `PP-OCRv6`.

use std::fmt;
use std::path::PathBuf;
use std::process::Command;

use clap::ValueEnum;
use oar_ocr::core::config::onnx::{
    OrtCoreMLComputeUnits, OrtCoreMLConfig, OrtCoreMLModelFormat,
    OrtCoreMLSpecializationStrategy, OrtExecutionProvider, OrtGraphOptimizationLevel,
    OrtSessionConfig,
};
use sysinfo::System;

/// Selectable hardware profile (auto-detected or explicitly simulated/overridden via CLI).
#[derive(Debug, Clone, Copy, PartialEq, Eq, ValueEnum, Default)]
pub enum HardwareProfilePreset {
    /// Automatically detect the host computer's CPU, SIMD, RAM, and GPU/VRAM
    #[default]
    Auto,
    /// Profile: Intel CPU 6 Cores (12 Threads), 64GB RAM, 8GB VRAM (Discrete NVIDIA GPU)
    #[value(name = "intel-6c-64g-8vram")]
    Intel6c64g8vram,
    /// Profile: Mac Studio M1 (10 Cores, Apple Neural Engine, 32GB Unified RAM)
    #[value(name = "mac-m1-32g")]
    MacM1_32g,
    /// Profile: Mac Studio M5 Max (16 Cores, 40-Core GPU + Neural Engine, 64GB Unified RAM)
    #[value(name = "mac-m5-max-64g")]
    MacM5Max64g,
    /// Force pure CPU + SIMD execution (disables GPU/CoreML/CUDA providers)
    #[value(name = "cpu-simd")]
    CpuSimdOnly,
}

/// Detected SIMD instruction set used for image preprocessing, tensor normalization, and pixel ops.
#[allow(dead_code)]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SimdInstructionSet {
    /// ARM64 128-bit Advanced SIMD (Apple Silicon M1..M5 / ARM64 Linux)
    Arm64Neon,
    /// x86_64 512-bit Vector Extensions (Intel Xeon / Ice Lake / Zen 4+)
    X86Avx512,
    /// x86_64 256-bit AVX2 + FMA3 (Intel Core Haswell+ / AMD Zen+)
    X86Avx2Fma,
    /// x86_64 128-bit SSE4.1
    X86Sse41,
    /// Portable scalar / autovectorized fallback
    Scalar,
}

impl fmt::Display for SimdInstructionSet {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Arm64Neon => write!(f, "ARM64 NEON (128-bit ASIMD)"),
            Self::X86Avx512 => write!(f, "x86_64 AVX-512F/BW (512-bit SIMD)"),
            Self::X86Avx2Fma => write!(f, "x86_64 AVX2 + FMA (256-bit SIMD)"),
            Self::X86Sse41 => write!(f, "x86_64 SSE4.1 (128-bit SIMD)"),
            Self::Scalar => write!(f, "Scalar (Fallback)"),
        }
    }
}

/// Hardware accelerator tier available for ONNX Runtime (PP-OCRv6).
#[allow(dead_code)]
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum AcceleratorBackend {
    /// Apple Silicon CoreML (CPU + GPU + 16-core Apple Neural Engine via Unified Memory)
    AppleCoreML {
        chip_generation: String,
        unified_memory_gb: u64,
        prefer_fp16_gpu: bool,
    },
    /// NVIDIA CUDA / TensorRT discrete GPU with dedicated VRAM budget
    NvidiaCuda {
        gpu_name: String,
        vram_mb: u64,
        arena_limit_bytes: usize,
    },
    /// Intel OpenVINO (CPU / iGPU accelerator)
    IntelOpenVino { device_type: String },
    /// High-throughput Multi-Core SIMD CPU execution
    CpuSimd,
}

impl fmt::Display for AcceleratorBackend {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::AppleCoreML {
                chip_generation,
                unified_memory_gb,
                prefer_fp16_gpu,
            } => write!(
                f,
                "Apple CoreML ({chip_generation}, Neural Engine + GPU, {unified_memory_gb} GB Unified Memory{})",
                if *prefer_fp16_gpu { ", FP16-GPU" } else { "" }
            ),
            Self::NvidiaCuda {
                gpu_name,
                vram_mb,
                arena_limit_bytes,
            } => write!(
                f,
                "NVIDIA CUDA ({gpu_name}, {} MB VRAM, Arena limit: {} MB)",
                vram_mb,
                arena_limit_bytes / (1024 * 1024)
            ),
            Self::IntelOpenVino { device_type } => {
                write!(f, "Intel OpenVINO ({device_type})")
            }
            Self::CpuSimd => write!(f, "CPU Native SIMD (ONNX Runtime Level3)"),
        }
    }
}

/// Complete snapshot of the detected (or simulated) system hardware.
#[derive(Debug, Clone)]
pub struct HardwareCapabilities {
    pub profile_name: String,
    pub cpu_brand: String,
    pub physical_cores: usize,
    pub logical_cores: usize,
    pub total_ram_gb: u64,
    pub available_ram_gb: u64,
    pub vram_mb: Option<u64>,
    pub unified_memory: bool,
    pub simd: SimdInstructionSet,
    pub accelerator: AcceleratorBackend,
}

/// Computed execution plan tailored to the hardware capabilities.
#[derive(Debug, Clone)]
pub struct HardwareOptimizationPlan {
    pub capabilities: HardwareCapabilities,
    /// Number of concurrent PP-OCRv6 worker pipelines (each owning detector + recognizer sessions)
    pub ocr_workers: usize,
    /// Intra-op threads per ONNX session
    pub intra_threads_per_worker: usize,
    /// Inter-op threads per ONNX session
    pub inter_threads_per_worker: usize,
    /// Number of PDF pages rasterized and held in memory per OCR batch wave
    pub page_chunk_size: usize,
    /// Default rasterization DPI for pages routed to OCR
    pub default_render_dpi: f32,
    /// Standard PP-OCRv6 detection longest-side limit (px)
    pub detection_limit_standard: u32,
    /// Escalated PP-OCRv6 detection longest-side limit (px) for dense fine-print pages
    pub detection_limit_escalated: u32,
    /// Eagerly pre-allocate the escalated (2560px) detector when RAM >= 32 GB
    pub preload_escalated_detector: bool,
    /// Number of Rayon threads for parallel PDF content-stream & batch processing
    pub rayon_threads: usize,
}

impl HardwareOptimizationPlan {
    /// Detects host hardware or applies the requested preset and computes the optimal execution plan.
    pub fn from_preset(preset: HardwareProfilePreset) -> Self {
        let capabilities = match preset {
            HardwareProfilePreset::Auto => detect_host_hardware(false),
            HardwareProfilePreset::CpuSimdOnly => detect_host_hardware(true),
            HardwareProfilePreset::Intel6c64g8vram => HardwareCapabilities {
                profile_name: "Intel CPU 6 Cores, 64GB RAM, 8GB VRAM".to_string(),
                cpu_brand: "Intel(R) Core(TM) / Xeon(R) 6-Core Processor".to_string(),
                physical_cores: 6,
                logical_cores: 12,
                total_ram_gb: 64,
                available_ram_gb: 56,
                vram_mb: Some(8192),
                unified_memory: false,
                simd: if cfg!(target_arch = "x86_64") {
                    detect_runtime_simd()
                } else {
                    SimdInstructionSet::X86Avx2Fma
                },
                accelerator: AcceleratorBackend::NvidiaCuda {
                    gpu_name: "Discrete GPU (8GB VRAM)".to_string(),
                    vram_mb: 8192,
                    // Reserve 6 GB of 8 GB VRAM for ONNX Runtime arena to prevent OOM
                    arena_limit_bytes: 6 * 1024 * 1024 * 1024,
                },
            },
            HardwareProfilePreset::MacM1_32g => HardwareCapabilities {
                profile_name: "Mac Studio M1, 32GB RAM".to_string(),
                cpu_brand: "Apple M1 Max (10-Core CPU, 16-Core Neural Engine)".to_string(),
                physical_cores: 10,
                logical_cores: 10,
                total_ram_gb: 32,
                available_ram_gb: 26,
                vram_mb: Some(24_576), // ~75% of 32GB Unified Memory accessible to GPU/ANE
                unified_memory: true,
                simd: SimdInstructionSet::Arm64Neon,
                accelerator: AcceleratorBackend::AppleCoreML {
                    chip_generation: "Apple M1 Max".to_string(),
                    unified_memory_gb: 32,
                    prefer_fp16_gpu: true,
                },
            },
            HardwareProfilePreset::MacM5Max64g => HardwareCapabilities {
                profile_name: "Mac Studio M5 Max, 64GB RAM".to_string(),
                cpu_brand: "Apple M5 Max (16-Core CPU, 40-Core GPU, 16-Core Neural Engine)"
                    .to_string(),
                physical_cores: 16,
                logical_cores: 16,
                total_ram_gb: 64,
                available_ram_gb: 54,
                vram_mb: Some(49_152), // ~75% of 64GB Unified Memory
                unified_memory: true,
                simd: SimdInstructionSet::Arm64Neon,
                accelerator: AcceleratorBackend::AppleCoreML {
                    chip_generation: "Apple M5 Max".to_string(),
                    unified_memory_gb: 64,
                    prefer_fp16_gpu: true,
                },
            },
        };

        Self::compute_plan(capabilities)
    }

    fn compute_plan(cap: HardwareCapabilities) -> Self {
        let phys = cap.physical_cores.max(1);
        let ram_gb = cap.total_ram_gb.max(4);

        // Determine worker concurrency, intra-op threads, chunk size, and DPI based on
        // the specific hardware architecture (Discrete GPU vs Apple Silicon M1 vs M5 Max vs CPU).
        let (ocr_workers, intra_threads, page_chunk_size, default_dpi) = match &cap.accelerator {
            AcceleratorBackend::NvidiaCuda { vram_mb, .. } => {
                // Discrete GPU (e.g. Intel 6 Cores, 64GB RAM, 8GB VRAM):
                // Each PP-OCRv6 session pair + arena takes ~1.5-2.5 GB VRAM at 2560px escalated resolution.
                // With 8 GB VRAM: 2 concurrent GPU/CPU-hybrid workers, 3 intra-threads each (2 * 3 = 6 physical cores!),
                // and 64 GB system RAM easily holds 16 rendered pages per chunk.
                let max_vram_workers = ((*vram_mb as usize) / 3500).clamp(1, 4);
                let cpu_workers = (phys / 3).clamp(1, 4);
                let workers = max_vram_workers.min(cpu_workers).max(1);
                let intra = (phys / workers).clamp(2, 4);
                let chunk = if ram_gb >= 64 {
                    16
                } else if ram_gb >= 32 {
                    12
                } else {
                    8
                };
                (workers, intra, chunk, 150.0)
            }
            AcceleratorBackend::AppleCoreML {
                chip_generation,
                unified_memory_gb,
                ..
            } => {
                // Apple Silicon Unified Memory (e.g. Mac Studio M1 32GB vs Mac Studio M5 Max 64GB):
                // M5 Max (16 cores, 64GB RAM) has ultra-high memory bandwidth (>500 GB/s):
                // scales to 5-6 parallel workers with 2-3 intra-threads, 24-page chunks, and 180 DPI.
                // M1 / M1 Max (8-10 cores, 32GB RAM) runs best with 3 workers x 3 intra-threads (9 cores active,
                // 1 core free for Quartz/PDFium rendering), 12-page chunks, and 150 DPI.
                let is_ultra_or_m4_m5_max = chip_generation.contains("M5")
                    || chip_generation.contains("M4 Max")
                    || chip_generation.contains("Ultra")
                    || (phys >= 14 && *unified_memory_gb >= 64);

                if is_ultra_or_m4_m5_max {
                    let workers = (phys / 3).clamp(4, 6);
                    let intra = (phys / workers).clamp(2, 3);
                    (workers, intra, 24, 180.0)
                } else if *unified_memory_gb >= 32 && phys >= 8 {
                    // Mac Studio M1 (10 cores, 32GB RAM)
                    let workers = (phys / 3).clamp(2, 3);
                    let intra = (phys / workers).clamp(2, 3);
                    (workers, intra, 12, 150.0)
                } else {
                    // Base M1/M2/M3 with 8-16GB RAM
                    let workers = (phys / 4).clamp(1, 2);
                    let intra = (phys / workers).clamp(2, 4);
                    (workers, intra, 6, 150.0)
                }
            }
            AcceleratorBackend::IntelOpenVino { .. } | AcceleratorBackend::CpuSimd => {
                // Pure CPU + SIMD (AVX-512 / AVX2 / NEON):
                // Memory-bandwidth bound beyond 3-4 workers on dual-channel DDR4/DDR5,
                // scales up to 4 workers on 64GB+ workstations.
                let max_workers = if ram_gb >= 64 { 4 } else { 3 };
                let workers = (phys / 3).clamp(1, max_workers);
                let intra = (phys / workers).clamp(2, 4);
                let chunk = (workers * 4).clamp(4, 16);
                (workers, intra, chunk, 150.0)
            }
        };

        // Preload escalated 2560px detector when system has >= 32 GB RAM
        let preload_escalated_detector = ram_gb >= 32;
        let rayon_threads = cap.logical_cores.clamp(1, 16);

        Self {
            capabilities: cap,
            ocr_workers,
            intra_threads_per_worker: intra_threads,
            inter_threads_per_worker: 1,
            page_chunk_size,
            default_render_dpi: default_dpi,
            detection_limit_standard: 960,
            detection_limit_escalated: 2560,
            preload_escalated_detector,
            rayon_threads,
        }
    }

    /// Builds an `OrtSessionConfig` optimized for this hardware plan.
    ///
    /// If `allow_accelerator` is true, configures the primary hardware execution provider
    /// (CoreML on Apple Silicon, CUDA on NVIDIA GPUs, OpenVINO on Intel) followed by
    /// the Level-3 optimized SIMD CPU fallback provider.
    pub fn build_ort_session_config(
        &self,
        allow_accelerator: bool,
        cache_dir: Option<&PathBuf>,
    ) -> OrtSessionConfig {
        let mut config = OrtSessionConfig::new()
            .with_intra_threads(self.intra_threads_per_worker.max(1))
            .with_inter_threads(self.inter_threads_per_worker.max(1))
            .with_parallel_execution(false)
            .with_optimization_level(OrtGraphOptimizationLevel::All)
            .with_memory_pattern(true)
            .with_log_severity_level(3); // Error level only

        if !allow_accelerator {
            return config.with_execution_providers(vec![OrtExecutionProvider::CPU]);
        }

        match &self.capabilities.accelerator {
            AcceleratorBackend::AppleCoreML {
                prefer_fp16_gpu, ..
            } => {
                let mut coreml_cfg = OrtCoreMLConfig {
                    compute_units: Some(OrtCoreMLComputeUnits::All),
                    model_format: Some(OrtCoreMLModelFormat::MLProgram),
                    // PP-OCRv6 text recognition uses dynamic widths per line crop,
                    // so static_input_shapes must be false to prevent CoreML re-compilation overhead.
                    static_input_shapes: Some(false),
                    specialization_strategy: Some(OrtCoreMLSpecializationStrategy::FastPrediction),
                    allow_low_precision_accumulation_on_gpu: Some(*prefer_fp16_gpu),
                    profile_compute_plan: Some(false),
                    model_cache_dir: cache_dir.map(|p| p.to_string_lossy().into_owned()),
                };
                if coreml_cfg.model_cache_dir.is_none() {
                    coreml_cfg.model_cache_dir = dirs::cache_dir().map(|d| {
                        let p = d.join("pdf-inspector").join("coreml-cache");
                        let _ = std::fs::create_dir_all(&p);
                        p.to_string_lossy().into_owned()
                    });
                }
                config = config
                    .with_coreml_config(coreml_cfg)
                    .with_execution_providers(vec![
                        OrtExecutionProvider::CoreML {
                            ane_only: Some(false),
                            subgraphs: Some(true),
                        },
                        OrtExecutionProvider::CPU,
                    ]);
            }
            AcceleratorBackend::NvidiaCuda {
                arena_limit_bytes, ..
            } => {
                config = config.with_execution_providers(vec![
                    OrtExecutionProvider::CUDA {
                        device_id: Some(0),
                        gpu_mem_limit: Some(*arena_limit_bytes),
                        arena_extend_strategy: Some("NextPowerOfTwo".to_string()),
                        // "Default" avoids per-crop-width cuDNN exhaustive search stalls in PP-OCRv6
                        cudnn_conv_algo_search: Some("Default".to_string()),
                        cudnn_conv_use_max_workspace: Some(true),
                    },
                    OrtExecutionProvider::CPU,
                ]);
            }
            AcceleratorBackend::IntelOpenVino { device_type } => {
                config = config.with_execution_providers(vec![
                    OrtExecutionProvider::OpenVINO {
                        device_type: Some(device_type.clone()),
                        num_threads: Some(self.intra_threads_per_worker),
                    },
                    OrtExecutionProvider::CPU,
                ]);
            }
            AcceleratorBackend::CpuSimd => {
                config = config.with_execution_providers(vec![OrtExecutionProvider::CPU]);
            }
        }

        config
    }

    /// Prints a human-readable summary of the detected hardware and optimization strategy.
    pub fn format_summary(&self) -> String {
        let cap = &self.capabilities;
        let vram_str = match (cap.vram_mb, cap.unified_memory) {
            (Some(mb), true) => format!(
                "{:.1} GB Unified Memory Pool (GPU + Neural Engine)",
                mb as f64 / 1024.0
            ),
            (Some(mb), false) => format!("{:.1} GB dedicated VRAM", mb as f64 / 1024.0),
            (None, _) => "No dedicated VRAM detected (shared/CPU)".to_string(),
        };

        format!(
            "Hardware Profile:        {}\n\
             CPU:                     {} ({} physical cores / {} threads)\n\
             SIMD Instruction Set:    {}\n\
             Memory (RAM):            {} GB total ({} GB available)\n\
             GPU / VRAM:              {}\n\
             OCR Accelerator:         {}\n\
             PP-OCRv6 Tuning:         {} parallel workers × {} intra-op threads | Batch chunk: {} pages | Render DPI: {:.0} | 2560px detector preload: {}",
            cap.profile_name,
            cap.cpu_brand,
            cap.physical_cores,
            cap.logical_cores,
            cap.simd,
            cap.total_ram_gb,
            cap.available_ram_gb,
            vram_str,
            cap.accelerator,
            self.ocr_workers,
            self.intra_threads_per_worker,
            self.page_chunk_size,
            self.default_render_dpi,
            if self.preload_escalated_detector {
                "active (RAM >= 32 GB)"
            } else {
                "lazy (memory-conserving)"
            }
        )
    }
}

/// Detects the active SIMD instruction set supported by the current CPU at runtime.
pub fn detect_runtime_simd() -> SimdInstructionSet {
    #[cfg(target_arch = "aarch64")]
    {
        // ARM64 (Apple Silicon M1..M5 and ARMv8+ Linux) guarantees NEON / ASIMD.
        return SimdInstructionSet::Arm64Neon;
    }

    #[cfg(any(target_arch = "x86", target_arch = "x86_64"))]
    {
        if std::arch::is_x86_feature_detected!("avx512f")
            && std::arch::is_x86_feature_detected!("avx512bw")
        {
            return SimdInstructionSet::X86Avx512;
        }
        if std::arch::is_x86_feature_detected!("avx2")
            && std::arch::is_x86_feature_detected!("fma")
        {
            return SimdInstructionSet::X86Avx2Fma;
        }
        if std::arch::is_x86_feature_detected!("sse4.1") {
            return SimdInstructionSet::X86Sse41;
        }
    }

    #[allow(unreachable_code)]
    SimdInstructionSet::Scalar
}

/// Inspects the host machine's CPU, SIMD, RAM, and GPU/VRAM.
fn detect_host_hardware(force_cpu_only: bool) -> HardwareCapabilities {
    let mut sys_opt = System::new().ok();
    if let Some(sys) = sys_opt.as_mut() {
        sys.refresh_cpu_all();
        sys.refresh_memory();
    }

    let logical_cores = std::thread::available_parallelism()
        .map(std::num::NonZeroUsize::get)
        .unwrap_or_else(|_| {
            sys_opt
                .as_ref()
                .map(|s| s.cpus().len().max(1))
                .unwrap_or(1)
        });
    let physical_cores = System::physical_core_count().unwrap_or(logical_cores).max(1);

    let cpu_brand = sys_opt
        .as_ref()
        .and_then(|s| s.cpus().first())
        .map(|cpu| cpu.brand().trim().to_string())
        .filter(|b| !b.is_empty())
        .unwrap_or_else(|| format!("{} CPU", std::env::consts::ARCH));

    // Round total RAM to nearest GB (using GiB = 1024^3 bytes)
    let total_ram_bytes = sys_opt
        .as_ref()
        .map(|s| s.total_memory())
        .unwrap_or(16 * 1024 * 1024 * 1024);
    let available_ram_bytes = sys_opt
        .as_ref()
        .map(|s| s.available_memory())
        .unwrap_or(8 * 1024 * 1024 * 1024);
    let total_ram_gb = ((total_ram_bytes as f64) / (1024.0 * 1024.0 * 1024.0)).round() as u64;
    let available_ram_gb = ((available_ram_bytes as f64) / (1024.0 * 1024.0 * 1024.0))
        .round()
        .max(1.0) as u64;

    let simd = detect_runtime_simd();

    let is_apple_silicon = cfg!(target_os = "macos") && cfg!(target_arch = "aarch64");
    if is_apple_silicon {
        let unified_vram_mb = (total_ram_gb * 1024 * 3) / 4;
        let prefer_fp16 = true;
        let accelerator = if force_cpu_only {
            AcceleratorBackend::CpuSimd
        } else {
            AcceleratorBackend::AppleCoreML {
                chip_generation: cpu_brand.clone(),
                unified_memory_gb: total_ram_gb,
                prefer_fp16_gpu: prefer_fp16,
            }
        };
        return HardwareCapabilities {
            profile_name: format!("Apple Silicon ({cpu_brand}, {total_ram_gb}GB Unified RAM)"),
            cpu_brand,
            physical_cores,
            logical_cores,
            total_ram_gb,
            available_ram_gb,
            vram_mb: Some(unified_vram_mb),
            unified_memory: true,
            simd,
            accelerator,
        };
    }

    // Check for discrete NVIDIA GPU (via nvidia-smi or Linux sysfs)
    let detected_gpu = if force_cpu_only {
        None
    } else {
        probe_discrete_gpu()
    };

    let (vram_mb, accelerator, profile_name) = match detected_gpu {
        Some((gpu_name, vram_mb)) if vram_mb > 0 => {
            // Reserve 75% of dedicated VRAM for ONNX Runtime CUDA arena
            let arena_limit_bytes = ((vram_mb as usize) * 1024 * 1024 * 3) / 4;
            let vram_gb = (vram_mb as f64 / 1024.0).round() as u64;
            (
                Some(vram_mb),
                AcceleratorBackend::NvidiaCuda {
                    gpu_name: gpu_name.clone(),
                    vram_mb,
                    arena_limit_bytes,
                },
                format!(
                    "{cpu_brand} ({physical_cores} Cores, {total_ram_gb}GB RAM, {vram_gb}GB VRAM [{gpu_name}])"
                ),
            )
        }
        _ => (
            None,
            AcceleratorBackend::CpuSimd,
            format!("{cpu_brand} ({physical_cores} Cores, {total_ram_gb}GB RAM, SIMD-CPU)"),
        ),
    };

    HardwareCapabilities {
        profile_name,
        cpu_brand,
        physical_cores,
        logical_cores,
        total_ram_gb,
        available_ram_gb,
        vram_mb,
        unified_memory: false,
        simd,
        accelerator,
    }
}

/// Probes discrete NVIDIA / Linux DRM GPU name and total VRAM in MiB.
fn probe_discrete_gpu() -> Option<(String, u64)> {
    // 1. Check Linux DRM sysfs (`mem_info_vram_total`) first — fast and requires no subprocess
    #[cfg(target_os = "linux")]
    if let Ok(entries) = std::fs::read_dir("/sys/class/drm") {
        for entry in entries.flatten() {
            let vram_path = entry.path().join("device").join("mem_info_vram_total");
            if let Ok(raw) = std::fs::read_to_string(&vram_path)
                && let Ok(bytes) = raw.trim().parse::<u64>()
                && bytes > 0
            {
                let vram_mb = bytes / (1024 * 1024);
                return Some(("Linux DRM Discrete GPU".to_string(), vram_mb));
            }
        }
    }

    // 2. Probe `nvidia-smi` if installed
    let output = Command::new("nvidia-smi")
        .args(["--query-gpu=name,memory.total", "--format=csv,noheader,nounits"])
        .output()
        .ok()?;
    if !output.status.success() {
        return None;
    }
    let stdout = String::from_utf8_lossy(&output.stdout);
    let first_line = stdout.lines().next()?.trim();
    let (name, mem_str) = first_line.split_once(',')?;
    let vram_mb = mem_str.trim().parse::<u64>().ok()?;
    Some((name.trim().to_string(), vram_mb))
}

// ============================================================================
// Hardware-Accelerated SIMD Pixel & Image Kernels (NEON / AVX2 / SSE4.1)
// ============================================================================

/// Converts an RGBA8 pixel buffer (4 bytes/pixel) to RGB8 (3 bytes/pixel) using
/// hardware SIMD instructions (`ARM64 NEON` `vld4q_u8`/`vst3q_u8` or `x86_64 AVX2/SSE4.1`).
pub fn rgba_to_rgb_simd(rgba: &[u8], width: u32, height: u32, stride: usize) -> Vec<u8> {
    let w = width as usize;
    let h = height as usize;
    let mut rgb = vec![0u8; w * h * 3];

    for y in 0..h {
        let src_row = &rgba[y * stride..y * stride + w * 4];
        let dst_row = &mut rgb[y * w * 3..(y + 1) * w * 3];
        rgba_row_to_rgb_simd(src_row, dst_row);
    }

    rgb
}

fn rgba_row_to_rgb_simd(src: &[u8], dst: &mut [u8]) {
    #[cfg(target_arch = "aarch64")]
    {
        // SAFETY: ARM64 always supports NEON (`vld4q_u8` deinterleaves 16 RGBA pixels at once
        // into R, G, B, A 128-bit registers, and `vst3q_u8` stores 16 RGB pixels in one instruction).
        unsafe {
            use std::arch::aarch64::{vld4q_u8, vst3q_u8, uint8x16x3_t};
            let pixels = src.len() / 4;
            let chunks = pixels / 16;
            let mut s_ptr = src.as_ptr();
            let mut d_ptr = dst.as_mut_ptr();

            for _ in 0..chunks {
                let rgba16 = vld4q_u8(s_ptr);
                let rgb16 = uint8x16x3_t(rgba16.0, rgba16.1, rgba16.2);
                vst3q_u8(d_ptr, rgb16);
                s_ptr = s_ptr.add(64);
                d_ptr = d_ptr.add(48);
            }

            let rem_start = chunks * 16;
            for (rgba_px, rgb_px) in src[rem_start * 4..]
                .as_chunks::<4>()
                .0
                .iter()
                .zip(dst[rem_start * 3..].as_chunks_mut::<3>().0)
            {
                rgb_px[0] = rgba_px[0];
                rgb_px[1] = rgba_px[1];
                rgb_px[2] = rgba_px[2];
            }
            return;
        }
    }

    #[cfg(target_arch = "x86_64")]
    {
        if std::arch::is_x86_feature_detected!("ssse3") {
            // SAFETY: SSSE3 is checked at runtime; shuffles 4 RGBA pixels (16 bytes) into 12 RGB bytes per vector step.
            unsafe {
                rgba_row_to_rgb_ssse3(src, dst);
                return;
            }
        }
    }

    #[allow(unreachable_code)]
    for (rgba_px, rgb_px) in src
        .as_chunks::<4>()
        .0
        .iter()
        .zip(dst.as_chunks_mut::<3>().0)
    {
        rgb_px.copy_from_slice(&rgba_px[..3]);
    }
}

#[cfg(target_arch = "x86_64")]
#[target_feature(enable = "ssse3")]
unsafe fn rgba_row_to_rgb_ssse3(src: &[u8], dst: &mut [u8]) {
    use std::arch::x86_64::{_mm_loadu_si128, _mm_setr_epi8, _mm_shuffle_epi8, _mm_storeu_si128, __m128i};

    let mask = _mm_setr_epi8(0, 1, 2, 4, 5, 6, 8, 9, 10, 12, 13, 14, -1, -1, -1, -1);
    let pixels = src.len() / 4;
    // Ensure at least 4 extra bytes remain in dst so 16-byte unaligned store doesn't overrun buffer
    let safe_chunks = pixels.saturating_sub(2) / 4;

    let mut s_ptr = src.as_ptr();
    let mut d_ptr = dst.as_mut_ptr();

    for _ in 0..safe_chunks {
        let v = unsafe { _mm_loadu_si128(s_ptr as *const __m128i) };
        let shuffled = _mm_shuffle_epi8(v, mask);
        unsafe { _mm_storeu_si128(d_ptr as *mut __m128i, shuffled) };
        s_ptr = unsafe { s_ptr.add(16) };
        d_ptr = unsafe { d_ptr.add(12) };
    }

    let rem_start = safe_chunks * 4;
    for (rgba_px, rgb_px) in src[rem_start * 4..]
        .as_chunks::<4>()
        .0
        .iter()
        .zip(dst[rem_start * 3..].as_chunks_mut::<3>().0)
    {
        rgb_px.copy_from_slice(&rgba_px[..3]);
    }
}

/// Fast SIMD ink-density check on an RGB8 bitmap: counts non-white foreground pixels
/// (`R < 240 || G < 240 || B < 240`) to quickly skip blank/ solid-white pages before running
/// expensive PP-OCRv6 neural network inference.
pub fn has_meaningful_foreground_ink_simd(rgb: &[u8], min_ink_pixels: usize) -> bool {
    #[cfg(target_arch = "aarch64")]
    {
        // SAFETY: ARM64 NEON vector comparison across 48-byte (16-pixel) chunks
        unsafe {
            use std::arch::aarch64::{vaddvq_u8, vcltq_u8, vdupq_n_u8, vld1q_u8, vshrq_n_u8};
            let threshold = vdupq_n_u8(240);
            let mut ink_channels = 0usize;
            let min_channels = min_ink_pixels; // At least 1 channel < 240 per ink pixel

            let chunks = rgb.len() / 16;
            let mut ptr = rgb.as_ptr();
            for _ in 0..chunks {
                let v = vld1q_u8(ptr);
                // Mask is 0xFF where byte < 240, 0x00 otherwise; shift right by 7 to get 1 or 0
                let mask = vshrq_n_u8(vcltq_u8(v, threshold), 7);
                ink_channels += vaddvq_u8(mask) as usize;
                if ink_channels >= min_channels * 3 {
                    return true;
                }
                ptr = ptr.add(16);
            }
            for &b in &rgb[chunks * 16..] {
                if b < 240 {
                    ink_channels += 1;
                }
            }
            return ink_channels >= min_channels;
        }
    }

    #[cfg(not(target_arch = "aarch64"))]
    {
        let mut ink_count = 0usize;
        for px in rgb.as_chunks::<3>().0 {
            if px[0] < 240 || px[1] < 240 || px[2] < 240 {
                ink_count += 1;
                if ink_count >= min_ink_pixels {
                    return true;
                }
            }
        }
        false
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_hardware_presets_produce_tailored_plans() {
        let intel_plan =
            HardwareOptimizationPlan::from_preset(HardwareProfilePreset::Intel6c64g8vram);
        assert_eq!(intel_plan.capabilities.physical_cores, 6);
        assert_eq!(intel_plan.capabilities.total_ram_gb, 64);
        assert_eq!(intel_plan.capabilities.vram_mb, Some(8192));
        assert!(intel_plan.preload_escalated_detector);
        assert!(matches!(
            intel_plan.capabilities.accelerator,
            AcceleratorBackend::NvidiaCuda { .. }
        ));

        let m1_plan = HardwareOptimizationPlan::from_preset(HardwareProfilePreset::MacM1_32g);
        assert_eq!(m1_plan.capabilities.physical_cores, 10);
        assert_eq!(m1_plan.capabilities.total_ram_gb, 32);
        assert_eq!(m1_plan.ocr_workers, 3);
        assert_eq!(m1_plan.intra_threads_per_worker, 3);
        assert_eq!(m1_plan.default_render_dpi, 150.0);

        let m5_plan = HardwareOptimizationPlan::from_preset(HardwareProfilePreset::MacM5Max64g);
        assert_eq!(m5_plan.capabilities.physical_cores, 16);
        assert_eq!(m5_plan.capabilities.total_ram_gb, 64);
        assert!(m5_plan.ocr_workers >= 5);
        assert_eq!(m5_plan.page_chunk_size, 24);
        assert_eq!(m5_plan.default_render_dpi, 180.0);
    }

    #[test]
    fn test_rgba_to_rgb_simd_correctness() {
        // Test 19 pixels (16 SIMD chunk + 3 scalar tail)
        let mut rgba = Vec::new();
        let mut expected_rgb = Vec::new();
        for i in 0..19u8 {
            rgba.extend_from_slice(&[i * 3, i * 3 + 1, i * 3 + 2, 255]);
            expected_rgb.extend_from_slice(&[i * 3, i * 3 + 1, i * 3 + 2]);
        }

        let actual = rgba_to_rgb_simd(&rgba, 19, 1, 19 * 4);
        assert_eq!(actual, expected_rgb);
    }

    #[test]
    fn test_ink_detection_simd() {
        let blank_white = vec![255u8; 300];
        assert!(!has_meaningful_foreground_ink_simd(&blank_white, 5));

        let mut with_ink = vec![255u8; 300];
        for i in 0..10 {
            with_ink[i * 3] = 20;
            with_ink[i * 3 + 1] = 20;
            with_ink[i * 3 + 2] = 20;
        }
        assert!(has_meaningful_foreground_ink_simd(&with_ink, 5));
    }
}
