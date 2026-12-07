//! Watchdog cut-off scenario across the public API (ADR 0007, ADR 0011):
//! drive train and emergency stop on two separate (mock) I²C descriptors,
//! sharing only the `TripFlag`, as wired by the `HardwareBuilder`.

use std::sync::Arc;

use embedded_hal_mock::eh1::i2c::{Mock, Transaction};
use terrarover_core::ports::{Drivetrain, EmergencyStop, PortError, WheelSpeeds};
use terrarover_core::safety::TripFlag;
use terrarover_core::units::Speed;
use terrarover_hardware::chips::{I2cAddress, Pca9685, PwmFrequency};
use terrarover_hardware::drivetrain::{MotorChannelMap, PcaDrivetrain};
use terrarover_hardware::emergency::PcaEmergencyStop;

const ADDR: u8 = 0x40;

/// Write of motor channels 0..=7 with the given OFF counts.
fn motors(values: [u16; 8]) -> Transaction {
    let mut bytes = vec![0x06];
    for v in values {
        bytes.extend_from_slice(&[0, 0, (v & 0xFF) as u8, (v >> 8) as u8]);
    }
    Transaction::write(ADDR, bytes)
}

fn chip(bus: &Mock) -> Pca9685<Mock> {
    Pca9685::attach(
        bus.clone(),
        I2cAddress::new_const(ADDR),
        PwmFrequency::SERVO_50_HZ,
    )
}

#[test]
fn cut_off_blocks_writes_then_full_rewrite_after_resume() {
    let forward = WheelSpeeds::sides(Speed::FULL_FORWARD, Speed::FULL_FORWARD);
    // Default map: forward channels 1, 2, 7, 5 at 4095; backward 0, 3, 6, 4 at 0.
    let forward_bytes = [0, 4095, 4095, 0, 0, 4095, 0, 4095];
    let mut control_bus = Mock::new(&[
        motors(forward_bytes),
        // After Resume: same order, written again because the cut-off made
        // the register cache stale.
        motors(forward_bytes),
        // Drop of the drive train.
        motors([0; 8]),
    ]);
    let mut supervisor_bus = Mock::new(&[
        Transaction::write(ADDR, vec![0xFD, 0x10]),
        Transaction::write(ADDR, vec![0xFD, 0x10]),
    ]);

    let flag = Arc::new(TripFlag::new());
    let mut drivetrain = PcaDrivetrain::new(
        chip(&control_bus),
        MotorChannelMap::default(),
        Arc::clone(&flag),
    )
    .unwrap();
    let emergency = PcaEmergencyStop::new(chip(&supervisor_bus));

    drivetrain.set_wheels(forward).unwrap();
    drivetrain.set_wheels(forward).unwrap(); // cached: no transaction

    // Supervisor: raise first, then cut, and repeat while raised.
    flag.raise();
    emergency.cut_all().unwrap();
    assert!(matches!(
        drivetrain.set_wheels(forward),
        Err(PortError::Unavailable { .. })
    ));
    assert!(drivetrain.brake().is_err());
    emergency.cut_all().unwrap();

    // Runtime: Resume accepted → flag lowered → next order rewrites everything.
    flag.clear();
    drivetrain.set_wheels(forward).unwrap();

    drop(drivetrain);
    control_bus.done();
    supervisor_bus.done();
}
