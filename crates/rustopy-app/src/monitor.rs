//! Resource usage of Rustopy itself and of the machine, for the details panel.

use crate::format;
use sysinfo::{get_current_pid, Pid, ProcessesToUpdate, System};

pub struct Monitor {
    sys: Option<System>,
    pid: Option<Pid>,
}

impl Monitor {
    pub fn new() -> Self {
        let sys = System::new().ok().map(|mut sys| {
            sys.refresh_cpu_all();
            sys
        });
        Monitor { sys, pid: get_current_pid().ok() }
    }

    /// One-line summary such as `CPU 3% · RAM 48.2 MB · System CPU 12%`.
    pub fn sample(&mut self) -> String {
        let Some(sys) = self.sys.as_mut() else {
            return "Resource usage unavailable".to_string();
        };
        sys.refresh_cpu_all();
        let cores = sys.cpus().len().max(1) as f32;
        let system_cpu = sys.global_cpu_usage();

        let (cpu, ram) = match self.pid {
            Some(pid) => {
                sys.refresh_processes(ProcessesToUpdate::Some(&[pid]), true);
                sys.process(pid)
                    .map(|p| (p.cpu_usage() / cores, p.memory()))
                    .unwrap_or((0.0, 0))
            }
            None => (0.0, 0),
        };
        format!("CPU {:.0}% · RAM {} · System CPU {:.0}%", cpu, format::bytes(ram), system_cpu)
    }
}

impl Default for Monitor {
    fn default() -> Self {
        Self::new()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sample_has_the_expected_shape() {
        let mut m = Monitor::new();
        let s = m.sample();
        if s != "Resource usage unavailable" {
            assert!(s.starts_with("CPU "), "{s}");
            assert!(s.contains("RAM "), "{s}");
            assert!(s.contains("System CPU"), "{s}");
        }
    }
}
