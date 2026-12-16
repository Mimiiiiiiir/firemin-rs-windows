#![cfg_attr(not(windows), allow(dead_code))]

#[cfg(not(windows))]
fn main() {
    eprintln!("Firemin-RS GUI currently targets Windows.");
}

#[cfg(windows)]
mod app {
    use eframe::egui;
    use std::{
        sync::{Arc, Mutex},
        thread,
        time::{Duration, Instant},
    };
    use sysinfo::{ProcessesToUpdate, System};
    use windows_sys::Win32::{
        Foundation::CloseHandle,
        System::{
            ProcessStatus::{EmptyWorkingSet, GetProcessMemoryInfo, PROCESS_MEMORY_COUNTERS},
            Threading::{OpenProcess, PROCESS_QUERY_INFORMATION, PROCESS_SET_QUOTA},
        },
    };

    #[derive(Clone)]
    struct Settings {
        interval_ms: u64,
        limit_mb: u64,
    }

    #[derive(Default, Clone)]
    struct Stats {
        firefox_processes: usize,
        working_set_mb: f64,
        last_trimmed: usize,
        trim_count: u64,
        last_check: String,
        status: String,
        log: Vec<String>,
    }

    struct Shared {
        running: bool,
        settings: Settings,
        stats: Stats,
    }

    fn timestamp() -> String {
        // Keep dependencies lean; elapsed-time display is enough for the log.
        format!("{:?}", std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap_or_default()
            .as_secs())
    }

    fn process_working_set(pid: u32) -> Option<u64> {
        unsafe {
            let handle = OpenProcess(PROCESS_QUERY_INFORMATION | PROCESS_SET_QUOTA, 0, pid);
            if handle.is_null() {
                return None;
            }

            let mut counters: PROCESS_MEMORY_COUNTERS = std::mem::zeroed();
            counters.cb = std::mem::size_of::<PROCESS_MEMORY_COUNTERS>() as u32;

            let ok = GetProcessMemoryInfo(
                handle,
                &mut counters,
                std::mem::size_of::<PROCESS_MEMORY_COUNTERS>() as u32,
            );
            let result = if ok != 0 {
                Some(counters.WorkingSetSize as u64)
            } else {
                None
            };
            CloseHandle(handle);
            result
        }
    }

    fn trim_process(pid: u32) -> bool {
        unsafe {
            let handle = OpenProcess(PROCESS_QUERY_INFORMATION | PROCESS_SET_QUOTA, 0, pid);
            if handle.is_null() {
                return false;
            }
            let ok = EmptyWorkingSet(handle);
            CloseHandle(handle);
            ok != 0
        }
    }

    fn worker(shared: Arc<Mutex<Shared>>) {
        let mut system = System::new();
        let mut previous_check = Instant::now();

        loop {
            let (running, settings) = {
                let state = shared.lock().unwrap();
                (state.running, state.settings.clone())
            };
            if !running {
                thread::sleep(Duration::from_millis(150));
                continue;
            }

            if previous_check.elapsed() < Duration::from_millis(settings.interval_ms) {
                thread::sleep(Duration::from_millis(100));
                continue;
            }
            previous_check = Instant::now();

            system.refresh_processes(ProcessesToUpdate::All, true);

            let pids: Vec<u32> = system
                .processes()
                .iter()
                .filter_map(|(pid, process)| {
                    process
                        .name()
                        .to_string_lossy()
                        .eq_ignore_ascii_case("firefox.exe")
                        .then_some(pid.as_u32())
                })
                .collect();

            let entries: Vec<(u32, u64)> = pids
                .into_iter()
                .filter_map(|pid| process_working_set(pid).map(|bytes| (pid, bytes)))
                .collect();

            let total: u64 = entries.iter().map(|(_, bytes)| *bytes).sum();
            let total_mb = total as f64 / 1_048_576.0;
            let threshold = settings.limit_mb * 1_048_576;

            let mut trimmed = 0usize;
            if total > threshold {
                for (pid, _) in &entries {
                    if trim_process(*pid) {
                        trimmed += 1;
                    }
                }
            }

            let mut state = shared.lock().unwrap();
            state.stats.firefox_processes = entries.len();
            state.stats.working_set_mb = total_mb;
            state.stats.last_trimmed = trimmed;
            state.stats.last_check = timestamp();
            state.stats.status = if entries.is_empty() {
                "Firefox not detected".to_string()
            } else if total > threshold {
                format!("Threshold exceeded, trim requested for {trimmed} process(es)")
            } else {
                "Monitoring".to_string()
            };
            if trimmed > 0 {
                state.stats.trim_count += trimmed as u64;
                let msg = format!(
                    "{} | Trimmed {} process(es), before-trim total {:.1} MB",
                    state.stats.last_check, trimmed, total_mb
                );
                state.stats.log.insert(0, msg);
                state.stats.log.truncate(80);
            }
        }
    }

    struct FireminApp {
        shared: Arc<Mutex<Shared>>,
        interval_ms: u64,
        limit_mb: u64,
    }

    impl FireminApp {
        fn new(shared: Arc<Mutex<Shared>>) -> Self {
            let (interval_ms, limit_mb) = {
                let s = shared.lock().unwrap();
                (s.settings.interval_ms, s.settings.limit_mb)
            };
            Self { shared, interval_ms, limit_mb }
        }
    }

    impl eframe::App for FireminApp {
        fn update(&mut self, ctx: &egui::Context, _frame: &mut eframe::Frame) {
            ctx.request_repaint_after(Duration::from_millis(500));

            egui::CentralPanel::default().show(ctx, |ui| {
                ui.horizontal(|ui| {
                    ui.heading("Firemin-RS");
                    ui.label(egui::RichText::new("Firefox memory monitor").weak());
                    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                        ui.label(egui::RichText::new("Rust edition").small().weak());
                    });
                });

                ui.separator();

                let (running, stats) = {
                    let s = self.shared.lock().unwrap();
                    (s.running, s.stats.clone())
                };

                ui.horizontal(|ui| {
                    ui.label("Status:");
                    let color = if running {
                        egui::Color32::from_rgb(70, 180, 110)
                    } else {
                        egui::Color32::GRAY
                    };
                    ui.colored_label(color, if running { "RUNNING" } else { "STOPPED" });
                    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                        if running {
                            if ui.button("Stop monitoring").clicked() {
                                self.shared.lock().unwrap().running = false;
                            }
                        } else if ui.button("Start monitoring").clicked() {
                            let mut s = self.shared.lock().unwrap();
                            s.settings.interval_ms = self.interval_ms;
                            s.settings.limit_mb = self.limit_mb;
                            s.running = true;
                        }
                    });
                });

                ui.add_space(8.0);
                ui.group(|ui| {
                    ui.label(egui::RichText::new("Monitoring settings").strong());
                    ui.add_space(4.0);
                    ui.horizontal(|ui| {
                        ui.label("Check interval:");
                        egui::ComboBox::from_id_salt("interval")
                            .selected_text(format!("{} ms", self.interval_ms))
                            .show_ui(ui, |ui| {
                                for v in [500_u64, 1000, 2000, 3000, 5000, 10000] {
                                    ui.selectable_value(&mut self.interval_ms, v, format!("{v} ms"));
                                }
                            });
                    });
                    ui.horizontal(|ui| {
                        ui.label("Firefox working-set limit:");
                        ui.add(egui::DragValue::new(&mut self.limit_mb).range(128..=32768).suffix(" MB"));
                    });
                    ui.label(egui::RichText::new("Settings are applied when you start monitoring.").small().weak());
                });

                ui.add_space(8.0);
                ui.group(|ui| {
                    ui.label(egui::RichText::new("Live statistics").strong());
                    egui::Grid::new("stats_grid").num_columns(2).spacing([24.0, 8.0]).show(ui, |ui| {
                        ui.label("Firefox processes:");
                        ui.monospace(stats.firefox_processes.to_string());
                        ui.end_row();

                        ui.label("Combined working set:");
                        ui.monospace(format!("{:.1} MB", stats.working_set_mb));
                        ui.end_row();

                        ui.label("Trim requests successful:");
                        ui.monospace(stats.trim_count.to_string());
                        ui.end_row();

                        ui.label("Last check:");
                        ui.monospace(if stats.last_check.is_empty() { "-".into() } else { stats.last_check.clone() });
                        ui.end_row();
                    });
                    ui.add_space(4.0);
                    ui.label(&stats.status);
                });

                ui.add_space(8.0);
                ui.group(|ui| {
                    ui.horizontal(|ui| {
                        ui.label(egui::RichText::new("Activity log").strong());
                        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                            if ui.small_button("Clear").clicked() {
                                self.shared.lock().unwrap().stats.log.clear();
                            }
                        });
                    });
                    egui::ScrollArea::vertical().max_height(130.0).show(ui, |ui| {
                        if stats.log.is_empty() {
                            ui.label(egui::RichText::new("No trim actions yet.").weak());
                        } else {
                            for line in &stats.log {
                                ui.monospace(line);
                            }
                        }
                    });
                });

                ui.add_space(8.0);
                ui.label(
                    egui::RichText::new(
                        "Note: EmptyWorkingSet trims resident pages; it does not free Firefox allocations. \
                         Pages may be loaded again later, and frequent trimming can increase hard page faults."
                    )
                    .small()
                    .weak()
                );
            });
        }
    }

    pub fn run() -> eframe::Result<()> {
        let shared = Arc::new(Mutex::new(Shared {
            running: false,
            settings: Settings { interval_ms: 2000, limit_mb: 700 },
            stats: Stats { status: "Ready".into(), ..Default::default() },
        }));

        let worker_state = Arc::clone(&shared);
        thread::Builder::new()
            .name("firemin-worker".into())
            .spawn(move || worker(worker_state))
            .expect("failed to start background worker");

        let options = eframe::NativeOptions {
            viewport: egui::ViewportBuilder::default()
                .with_inner_size([560.0, 610.0])
                .with_min_inner_size([500.0, 560.0])
                .with_title("Firemin-RS"),
            ..Default::default()
        };

        eframe::run_native(
            "Firemin-RS",
            options,
            Box::new(move |_cc| Ok(Box::new(FireminApp::new(shared)))),
        )
    }
}

#[cfg(windows)]
fn main() -> eframe::Result<()> {
    app::run()
}
