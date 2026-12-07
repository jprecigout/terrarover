//! Sharing one I²C bus between several adapters and threads.
//!
//! ADR 0004 planned `embedded_hal_bus::i2c::ArcMutexDevice`, but
//! `embedded-hal-bus` 0.3.0 (latest release) only offers borrowed devices for
//! I²C (`MutexDevice<'a>`, `RefCellDevice<'a>`, …) and a non-`Send` `RcDevice`.
//! A borrowed device cannot be moved into a `Box<dyn Port>` sent to the control
//! thread without leaking the mutex, which the ADR rules out. [`SharedI2c`] is
//! the owned equivalent: an `Arc<Mutex<Bus>>` implementing the `embedded-hal`
//! [`I2c`] trait, with the same locking granularity as `MutexDevice` (one lock
//! per transaction).

use std::sync::{Arc, Mutex, MutexGuard, PoisonError};

use embedded_hal::i2c::{ErrorType, I2c, Operation, SevenBitAddress};

/// Cloneable handle on an I²C bus shared through an `Arc<Mutex<_>>`.
///
/// Proxy pattern: forwards every operation to the real bus while holding the
/// lock for the duration of one transaction, so that transactions of different
/// adapters never interleave. Clones share the same bus.
#[derive(Debug)]
pub struct SharedI2c<BUS> {
    bus: Arc<Mutex<BUS>>,
}

impl<BUS> SharedI2c<BUS> {
    /// Takes ownership of `bus` and returns the first handle.
    #[must_use]
    pub fn new(bus: BUS) -> Self {
        Self {
            bus: Arc::new(Mutex::new(bus)),
        }
    }

    /// Locks the bus. A poisoned lock is recovered: a thread that panicked in
    /// the middle of a transaction leaves the kernel device usable, and
    /// refusing to talk to the motors afterwards would defeat the safe stop.
    fn lock(&self) -> MutexGuard<'_, BUS> {
        self.bus.lock().unwrap_or_else(PoisonError::into_inner)
    }
}

impl<BUS> Clone for SharedI2c<BUS> {
    fn clone(&self) -> Self {
        Self {
            bus: Arc::clone(&self.bus),
        }
    }
}

impl<BUS: ErrorType> ErrorType for SharedI2c<BUS> {
    type Error = BUS::Error;
}

impl<BUS: I2c> I2c<SevenBitAddress> for SharedI2c<BUS> {
    fn read(&mut self, address: u8, read: &mut [u8]) -> Result<(), Self::Error> {
        self.lock().read(address, read)
    }

    fn write(&mut self, address: u8, write: &[u8]) -> Result<(), Self::Error> {
        self.lock().write(address, write)
    }

    fn write_read(
        &mut self,
        address: u8,
        write: &[u8],
        read: &mut [u8],
    ) -> Result<(), Self::Error> {
        self.lock().write_read(address, write, read)
    }

    fn transaction(
        &mut self,
        address: u8,
        operations: &mut [Operation<'_>],
    ) -> Result<(), Self::Error> {
        self.lock().transaction(address, operations)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use embedded_hal_mock::eh1::i2c::{Mock, Transaction};

    #[test]
    fn clones_forward_to_the_same_bus_in_order() {
        let mut mock = Mock::new(&[
            Transaction::write(0x40, vec![1, 2]),
            Transaction::read(0x48, vec![7]),
            Transaction::write_read(0x48, vec![3], vec![9]),
        ]);
        let mut a = SharedI2c::new(mock.clone());
        let mut b = a.clone();
        a.write(0x40, &[1, 2]).unwrap();
        let mut byte = [0];
        b.read(0x48, &mut byte).unwrap();
        assert_eq!(byte, [7]);
        b.write_read(0x48, &[3], &mut byte).unwrap();
        assert_eq!(byte, [9]);
        mock.done();
    }

    #[test]
    fn poisoned_lock_is_recovered() {
        let mut mock = Mock::new(&[Transaction::write(0x40, vec![5])]);
        let shared = SharedI2c::new(mock.clone());
        let poisoner = shared.clone();
        let _ = std::thread::spawn(move || {
            let _guard = poisoner.lock();
            panic!("poison the bus lock");
        })
        .join();
        let mut handle = shared.clone();
        handle.write(0x40, &[5]).unwrap();
        mock.done();
    }
}
