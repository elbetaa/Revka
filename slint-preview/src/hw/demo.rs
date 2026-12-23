//! A pretend fan chip with the Z790 Dark Hero's headers, for trying the Cooling page and fan
//! control on a PC without a readable fan chip. Only used with GAMEKIT_DEMO_FANS=1.

use super::superio::{BoardReading, Fan};

pub struct Demo {
    pub labels: Vec<String>,
    pub duty: Vec<f32>,
    pub taken: Vec<bool>,
    max_rpm: Vec<f32>,
}

impl Demo {
    pub fn new() -> Self {
        let labels: Vec<String> = ["CHA_FAN1", "CPU_FAN", "CHA_FAN2", "CHA_FAN3", "CHA_FAN4", "W_PUMP+", "AIO_PUMP"].iter().map(|s| s.to_string()).collect();
        // W_PUMP+ has nothing plugged in.
        let max_rpm = vec![1800.0, 2000.0, 1800.0, 1800.0, 0.0, 0.0, 2800.0];
        let n = labels.len();
        Demo { labels, duty: vec![40.0, 45.0, 40.0, 40.0, 40.0, 100.0, 100.0], taken: vec![false; n], max_rpm }
    }

    pub fn read(&mut self) -> BoardReading {
        let fans = self
            .labels
            .iter()
            .enumerate()
            .map(|(i, l)| Fan { label: l.clone(), rpm: Some(self.max_rpm[i] * self.duty[i] / 100.0) })
            .collect();
        BoardReading { fans, board_c: Some(34.0), cpu_socket_c: Some(38.0) }
    }

    pub fn set(&mut self, i: usize, p: u8) -> bool {
        self.taken[i] = true;
        self.duty[i] = p as f32;
        true
    }

    pub fn restore(&mut self, i: usize) {
        self.taken[i] = false;
        self.duty[i] = if i >= 5 { 100.0 } else { 40.0 };
    }
}
