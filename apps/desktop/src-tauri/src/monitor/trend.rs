//! Shared, bounded, memory-only bucket averages. Missing modules never become artificial zeroes.
use super::{
    collect::{Modules, number},
    types::*,
};
use std::collections::VecDeque;
#[derive(Default)]
struct Bucket {
    at: i64,
    sums: [f64; 10],
    counts: [u32; 10],
    peak_cpu: f64,
    top_processes: Vec<TrendProcessSummary>,
}
fn summarize_top_processes(sample: &MonitorSample) -> Option<Vec<TrendProcessSummary>> {
    let source = sample
        .process_groups
        .as_deref()
        .filter(|list| !list.is_empty())
        .or_else(|| sample.processes.as_deref().filter(|list| !list.is_empty()))?;
    let mut ranked: Vec<&ProcessInfo> = source.iter().collect();
    ranked.sort_by(|a, b| {
        f64::from(b.cpu)
            .total_cmp(&f64::from(a.cpu))
            .then(b.memory_bytes.cmp(&a.memory_bytes))
            .then(a.pid.cmp(&b.pid))
    });
    Some(
        ranked
            .into_iter()
            .take(10)
            .map(|p| {
                let disk = match (p.disk_read_bytes_per_sec, p.disk_write_bytes_per_sec) {
                    (Some(r), Some(w)) => Some(number(f64::from(r) + f64::from(w))),
                    (Some(r), None) => Some(r),
                    (None, Some(w)) => Some(w),
                    (None, None) => None,
                };
                let net = match (p.net_down_bytes_per_sec, p.net_up_bytes_per_sec) {
                    (Some(d), Some(u)) => Some(number(f64::from(d) + f64::from(u))),
                    (Some(d), None) => Some(d),
                    (None, Some(u)) => Some(u),
                    (None, None) => None,
                };
                TrendProcessSummary {
                    pid: p.pid,
                    name: p.name.clone(),
                    bundle_id: p.bundle_id.clone(),
                    icon_path: p.icon_path.clone(),
                    kind: p.kind,
                    count: p.count,
                    cpu: p.cpu,
                    memory_bytes: p.memory_bytes,
                    disk_bytes_per_sec: disk,
                    net_bytes_per_sec: net,
                }
            })
            .collect(),
    )
}
#[derive(Default)]
pub struct Trend {
    buckets: VecDeque<Bucket>,
}
impl Trend {
    pub fn add(&mut self, sample: &MonitorSample, modules: &Modules, procs_refreshed: bool) {
        let at = sample.at.div_euclid(5000) * 5000;
        if self.buckets.back().is_some_and(|b| b.at > at) {
            return;
        }
        if self.buckets.back().is_none_or(|b| b.at != at) {
            self.buckets.push_back(Bucket {
                at,
                peak_cpu: -1.0,
                ..Bucket::default()
            });
        }
        while self.buckets.len() > 720
            || self.buckets.front().is_some_and(|b| b.at < at - 3_595_000)
        {
            self.buckets.pop_front();
        }
        let present = |m, value| modules.contains(&m).then_some(value).flatten();
        let values = [
            present(MonitorModule::Cpu, Some(f64::from(sample.cpu.usage))),
            present(
                MonitorModule::Gpu,
                sample.gpu.as_ref().map(|g| f64::from(g.usage)),
            ),
            present(
                MonitorModule::Memory,
                (sample.memory.total_bytes > 0)
                    .then(|| sample.memory.used_bytes as f64 / sample.memory.total_bytes as f64),
            ),
            present(
                MonitorModule::Disk,
                Some(f64::from(sample.disk.read_bytes_per_sec)),
            ),
            present(
                MonitorModule::Disk,
                Some(f64::from(sample.disk.write_bytes_per_sec)),
            ),
            present(
                MonitorModule::Network,
                Some(f64::from(sample.network.down_bytes_per_sec)),
            ),
            present(
                MonitorModule::Network,
                Some(f64::from(sample.network.up_bytes_per_sec)),
            ),
            present(
                MonitorModule::Sensors,
                sample
                    .sensors
                    .as_ref()
                    .and_then(|s| s.iter().map(|s| f64::from(s.celsius)).reduce(f64::max)),
            ),
            present(
                MonitorModule::Fans,
                sample
                    .fans
                    .as_ref()
                    .filter(|f| !f.is_empty())
                    .map(|f| f.iter().map(|f| f64::from(f.rpm)).sum::<f64>() / f.len() as f64),
            ),
            present(
                MonitorModule::Battery,
                sample.battery.as_ref().map(|b| f64::from(b.percent)),
            ),
        ];
        let b = self.buckets.back_mut().unwrap();
        for (i, value) in values.into_iter().enumerate() {
            if let Some(v) = value.filter(|v| v.is_finite()) {
                b.sums[i] += v;
                b.counts[i] += 1;
            }
        }
        let sample_cpu = f64::from(sample.cpu.usage);
        // Only lock `peak_cpu` on ticks where the process list actually refreshed; otherwise a 1s host CPU spike
        // would pin the previous second's idle process snapshot and block the real high-load snapshot arriving next.
        if procs_refreshed {
            if (b.top_processes.is_empty() || sample_cpu >= b.peak_cpu)
                && let Some(top) = summarize_top_processes(sample)
            {
                b.peak_cpu = sample_cpu;
                b.top_processes = top;
            }
        } else if b.top_processes.is_empty()
            && let Some(top) = summarize_top_processes(sample)
        {
            b.top_processes = top;
        }
    }
    pub fn points(&self) -> Vec<MonitorTrendPoint> {
        self.buckets
            .iter()
            .map(|b| {
                let v = |i: usize| {
                    (b.counts[i] > 0).then(|| number(b.sums[i] / f64::from(b.counts[i])))
                };
                MonitorTrendPoint {
                    at: b.at,
                    cpu: v(0),
                    gpu: v(1),
                    memory: v(2),
                    disk_read: v(3),
                    disk_write: v(4),
                    net_down: v(5),
                    net_up: v(6),
                    temperature: v(7),
                    fan_rpm: v(8),
                    battery: v(9),
                    top_processes: b.top_processes.clone(),
                }
            })
            .collect()
    }
}
