#![no_std]

//! A fixed-capacity SPSC queue and small fixed-point DSP primitive.
//!
//! The queue requires native pointer-width atomics on its target. Its
//! operations do not wait on a lock, but latency and atomic implementation
//! details are target-dependent; this crate makes no hard real-time timing
//! guarantee without measurements on the deployment hardware.

#[cfg(test)]
extern crate std;

#[cfg(not(target_has_atomic = "ptr"))]
compile_error!("realtime-micro-dsp requires target support for pointer-width atomics");

use core::cell::UnsafeCell;
use core::mem::MaybeUninit;
use core::sync::atomic::{AtomicUsize, Ordering};

pub struct RingBuffer<T, const N: usize> {
    slots: [UnsafeCell<MaybeUninit<T>>; N],
    head: AtomicUsize,
    tail: AtomicUsize,
}

// The split API gives the producer and consumer exclusive ownership of their
// respective indices; slot publication is synchronized through the atomics.
unsafe impl<T: Send, const N: usize> Sync for RingBuffer<T, N> {}

impl<T, const N: usize> RingBuffer<T, N> {
    pub fn new() -> Self {
        assert!(N > 0);
        Self {
            slots: [const { UnsafeCell::new(MaybeUninit::uninit()) }; N],
            head: AtomicUsize::new(0),
            tail: AtomicUsize::new(0),
        }
    }

    pub fn split(&mut self) -> (Producer<'_, T, N>, Consumer<'_, T, N>) {
        (Producer { ring: self }, Consumer { ring: self })
    }
}

impl<T, const N: usize> Default for RingBuffer<T, N> {
    fn default() -> Self {
        Self::new()
    }
}

impl<T, const N: usize> Drop for RingBuffer<T, N> {
    fn drop(&mut self) {
        let mut head = *self.head.get_mut();
        let tail = *self.tail.get_mut();
        while head != tail {
            let index = head % N;
            // Every published slot between head and tail was initialized.
            unsafe { self.slots[index].get_mut().assume_init_drop() };
            head = head.wrapping_add(1);
        }
    }
}

pub struct Producer<'a, T, const N: usize> {
    ring: &'a RingBuffer<T, N>,
}

pub struct Consumer<'a, T, const N: usize> {
    ring: &'a RingBuffer<T, N>,
}

impl<T, const N: usize> Producer<'_, T, N> {
    /// Pushes an item, returning it unchanged if the bounded queue is full.
    pub fn try_push(&mut self, value: T) -> Result<(), T> {
        let tail = self.ring.tail.load(Ordering::Relaxed);
        let head = self.ring.head.load(Ordering::Acquire);
        if tail.wrapping_sub(head) >= N {
            return Err(value);
        }
        let slot = self.ring.slots[tail % N].get();
        // The consumer cannot read this slot until the release-store below.
        unsafe { (*slot).write(value) };
        self.ring
            .tail
            .store(tail.wrapping_add(1), Ordering::Release);
        Ok(())
    }
}

impl<T, const N: usize> Consumer<'_, T, N> {
    /// Pops the oldest item, or returns `None` when the queue is empty.
    pub fn try_pop(&mut self) -> Option<T> {
        let head = self.ring.head.load(Ordering::Relaxed);
        let tail = self.ring.tail.load(Ordering::Acquire);
        if head == tail {
            return None;
        }
        let slot = self.ring.slots[head % N].get();
        // Acquire of tail observes the producer's initialization.
        let value = unsafe { (*slot).assume_init_read() };
        self.ring
            .head
            .store(head.wrapping_add(1), Ordering::Release);
        Some(value)
    }
}

/// Multiplies signed Q1.15 samples with rounding and saturation.
pub fn multiply_q15(sample: i16, gain: i16) -> i16 {
    let product = i32::from(sample) * i32::from(gain);
    let scaled = if product >= 0 {
        (product + (1 << 14)) >> 15
    } else {
        -((-product + (1 << 14)) >> 15)
    };
    scaled.clamp(i32::from(i16::MIN), i32::from(i16::MAX)) as i16
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn queue_wraps_and_reports_full_and_empty() {
        let mut ring = RingBuffer::<u8, 2>::new();
        let (mut producer, mut consumer) = ring.split();
        assert_eq!(consumer.try_pop(), None);
        assert_eq!(producer.try_push(10), Ok(()));
        assert_eq!(producer.try_push(20), Ok(()));
        assert_eq!(producer.try_push(30), Err(30));
        assert_eq!(consumer.try_pop(), Some(10));
        assert_eq!(producer.try_push(30), Ok(()));
        assert_eq!(consumer.try_pop(), Some(20));
        assert_eq!(consumer.try_pop(), Some(30));
        assert_eq!(consumer.try_pop(), None);
    }

    #[test]
    fn producer_and_consumer_preserve_order_concurrently() {
        const ITEMS: usize = 100_000;
        let mut ring = RingBuffer::<usize, 64>::new();
        let (mut producer, mut consumer) = ring.split();

        std::thread::scope(|scope| {
            let producer_thread = scope.spawn(move || {
                for value in 0..ITEMS {
                    let mut pending = value;
                    loop {
                        match producer.try_push(pending) {
                            Ok(()) => break,
                            Err(returned) => {
                                pending = returned;
                                std::thread::yield_now();
                            }
                        }
                    }
                }
            });
            let consumer_thread = scope.spawn(move || {
                for expected in 0..ITEMS {
                    loop {
                        if let Some(value) = consumer.try_pop() {
                            assert_eq!(value, expected);
                            break;
                        }
                        std::thread::yield_now();
                    }
                }
            });

            producer_thread.join().unwrap();
            consumer_thread.join().unwrap();
        });
    }

    #[test]
    fn drops_remaining_queued_values() {
        use core::sync::atomic::{AtomicUsize, Ordering};
        use std::sync::Arc;

        #[derive(Debug)]
        struct Tracked(Arc<AtomicUsize>);
        impl Drop for Tracked {
            fn drop(&mut self) {
                self.0.fetch_add(1, Ordering::SeqCst);
            }
        }

        let drops = Arc::new(AtomicUsize::new(0));
        {
            let mut ring = RingBuffer::<Tracked, 2>::new();
            let (mut producer, _) = ring.split();
            producer.try_push(Tracked(drops.clone())).unwrap();
        }
        assert_eq!(drops.load(Ordering::SeqCst), 1);
    }

    #[test]
    fn q15_multiply_rounds_and_saturates() {
        assert_eq!(multiply_q15(16_384, 16_384), 8_192);
        assert_eq!(multiply_q15(i16::MAX, i16::MAX), 32_766);
        assert_eq!(multiply_q15(i16::MIN, i16::MIN), i16::MAX);
        assert_eq!(multiply_q15(i16::MIN, i16::MAX), -32_767);
    }
}
