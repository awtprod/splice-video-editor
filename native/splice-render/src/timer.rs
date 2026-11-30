//! GPU timestamps around submitted work, for benchmarks: [`GpuTimer::mark`] records a
//! timestamp after everything submitted before it, so the difference between two marks is
//! the GPU time of the work submitted between them. Needs the device created with
//! [`crate::GpuOptions::timestamps`] on an adapter that supports timestamps inside encoders.

use crate::{Error, Gpu, Result};

const SLOTS: u32 = 64;

pub struct GpuTimer {
    set: wgpu::QuerySet,
    resolve: wgpu::Buffer,
    read: wgpu::Buffer,
    next: u32,
    period_ns: f32,
}

impl GpuTimer {
    /// `None` if the device was not created with timestamps.
    pub fn new(gpu: &Gpu) -> Option<GpuTimer> {
        let needed = wgpu::Features::TIMESTAMP_QUERY | wgpu::Features::TIMESTAMP_QUERY_INSIDE_ENCODERS;
        if !gpu.device.features().contains(needed) {
            return None;
        }
        let set = gpu.device.create_query_set(&wgpu::QuerySetDescriptor {
            label: Some("timer"),
            ty: wgpu::QueryType::Timestamp,
            count: SLOTS,
        });
        let size = SLOTS as u64 * 8;
        let resolve = gpu.device.create_buffer(&wgpu::BufferDescriptor {
            label: Some("timer resolve"),
            size,
            usage: wgpu::BufferUsages::QUERY_RESOLVE | wgpu::BufferUsages::COPY_SRC,
            mapped_at_creation: false,
        });
        let read = gpu.device.create_buffer(&wgpu::BufferDescriptor {
            label: Some("timer read"),
            size,
            usage: wgpu::BufferUsages::COPY_DST | wgpu::BufferUsages::MAP_READ,
            mapped_at_creation: false,
        });
        Some(GpuTimer { set, resolve, read, next: 0, period_ns: gpu.queue.get_timestamp_period() })
    }

    /// Records a timestamp after all work submitted so far. Returns its slot.
    pub fn mark(&mut self, gpu: &Gpu) -> Result<u32> {
        if self.next >= SLOTS {
            return Err(Error::Unsupported("timer: out of slots, call read()".into()));
        }
        let i = self.next;
        self.next += 1;
        let mut encoder = gpu.device.create_command_encoder(&Default::default());
        encoder.write_timestamp(&self.set, i);
        gpu.queue.submit([encoder.finish()]);
        Ok(i)
    }

    /// Waits for the GPU and returns the marks recorded since the last read, in milliseconds
    /// from the first, then starts over.
    pub fn read(&mut self, gpu: &Gpu) -> Result<Vec<f64>> {
        let n = self.next;
        self.next = 0;
        if n == 0 {
            return Ok(vec![]);
        }
        let mut encoder = gpu.device.create_command_encoder(&Default::default());
        encoder.resolve_query_set(&self.set, 0..n, &self.resolve, 0);
        encoder.copy_buffer_to_buffer(&self.resolve, 0, &self.read, 0, n as u64 * 8);
        gpu.queue.submit([encoder.finish()]);
        let slice = self.read.slice(..n as u64 * 8);
        let (tx, rx) = std::sync::mpsc::channel();
        slice.map_async(wgpu::MapMode::Read, move |r| {
            let _ = tx.send(r);
        });
        gpu.wait();
        rx.recv().map_err(|e| Error::Map(e.to_string()))?.map_err(|e| Error::Map(e.to_string()))?;
        let data = slice.get_mapped_range().map_err(|e| Error::Map(format!("{e:?}")))?;
        let ticks: Vec<u64> = data.as_chunks::<8>().0.iter().map(|b| u64::from_le_bytes(*b)).collect();
        drop(data);
        self.read.unmap();
        let first = ticks[0];
        Ok(ticks.iter().map(|t| t.wrapping_sub(first) as f64 * self.period_ns as f64 / 1e6).collect())
    }
}
