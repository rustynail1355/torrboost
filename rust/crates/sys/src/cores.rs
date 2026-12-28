//! Сколько ядер можно занять. Программа остаётся на нескольких ядрах из тех, что ей дала система.

use std::io;
use std::sync::{Mutex, PoisonError};

/// Ядра, которые были у программы, пока мы их не ограничили.
static ALL: Mutex<Option<Vec<usize>>> = Mutex::new(None);

/// Оставляет программе `n` ядер, 0 — все, что были до предела. Возвращает, сколько осталось и сколько было.
/// Звать из главного потока, пока рабочих нет: в Linux предел наследуют только потоки и программы, запущенные после.
pub fn limit_cores(n: usize) -> io::Result<(usize, usize)> {
    let mut was = ALL.lock().unwrap_or_else(PoisonError::into_inner);
    let all = match &*was {
        Some(a) => a.clone(),
        None => os::get()?,
    };
    let mut mine = all.clone();
    let limited = n > 0 && n < all.len();
    if limited {
        mine = os::best(&all);
        mine.truncate(n);
    }
    // Не ограничиваем — и не закрепляем: ядра, которые включат позже, тоже достанутся нам.
    if limited || was.is_some() {
        os::set(&mine)?;
    }
    let count = (mine.len(), all.len());
    *was = limited.then_some(all);
    Ok(count)
}

#[cfg(any(target_os = "linux", target_os = "android"))]
mod os {
    use std::cmp::Reverse;
    use std::io;
    use std::mem::{size_of, zeroed};
    use std::path::Path;

    const MAX: usize = 8 * size_of::<libc::cpu_set_t>();

    pub fn get() -> io::Result<Vec<usize>> {
        let mut s: libc::cpu_set_t = unsafe { zeroed() };
        if unsafe { libc::sched_getaffinity(0, size_of::<libc::cpu_set_t>(), &mut s) } != 0 {
            return Err(io::Error::last_os_error());
        }
        Ok((0..MAX).filter(|&i| unsafe { libc::CPU_ISSET(i, &s) }).collect())
    }

    pub fn set(cores: &[usize]) -> io::Result<()> {
        let mut s: libc::cpu_set_t = unsafe { zeroed() };
        cores.iter().filter(|i| **i < MAX).for_each(|&i| unsafe { libc::CPU_SET(i, &mut s) });
        match unsafe { libc::sched_setaffinity(0, size_of::<libc::cpu_set_t>(), &s) } {
            0 => Ok(()),
            _ => Err(io::Error::last_os_error()),
        }
    }

    pub fn best(all: &[usize]) -> Vec<usize> {
        order(all, Path::new("/sys/devices/system/cpu"))
    }

    /// Сначала быстрые ядра, вторые половины одного и того же ядра — последними. Среди равных — с конца: на первом
    /// система обычно обслуживает устройства.
    pub fn order(all: &[usize], root: &Path) -> Vec<usize> {
        let read = |i: usize, f: &str| std::fs::read_to_string(root.join(format!("cpu{i}/{f}"))).unwrap_or_default().trim().to_string();
        let twins: Vec<String> = all.iter().map(|&i| read(i, "topology/thread_siblings_list")).collect();
        let mut v: Vec<_> = (0..all.len())
            .map(|k| {
                let second = !twins[k].is_empty() && twins[..k].contains(&twins[k]);
                let speed: u64 = read(all[k], "cpufreq/cpuinfo_max_freq").parse().unwrap_or(0);
                (second, Reverse(speed), Reverse(all[k]))
            })
            .collect();
        v.sort_unstable();
        v.into_iter().map(|x| x.2.0).collect()
    }
}

#[cfg(windows)]
mod os {
    use std::cmp::Reverse;
    use std::io;
    use std::ptr::null_mut;
    use windows_sys::Win32::System::SystemInformation::{GetSystemCpuSetInformation, SYSTEM_CPU_SET_INFORMATION};
    use windows_sys::Win32::System::Threading::{GetCurrentProcess, GetProcessAffinityMask, SetProcessAffinityMask};

    pub fn get() -> io::Result<Vec<usize>> {
        let (mut mine, mut system) = (0, 0);
        if unsafe { GetProcessAffinityMask(GetCurrentProcess(), &mut mine, &mut system) } == 0 {
            return Err(io::Error::last_os_error());
        }
        if mine == 0 {
            return Err(io::ErrorKind::Unsupported.into()); // больше 64 ядер: группы, одной маски на них нет
        }
        Ok((0..usize::BITS as usize).filter(|i| mine >> i & 1 == 1).collect())
    }

    pub fn set(cores: &[usize]) -> io::Result<()> {
        let mask = cores.iter().fold(0usize, |m, i| m | 1 << i);
        match unsafe { SetProcessAffinityMask(GetCurrentProcess(), mask) } {
            0 => Err(io::Error::last_os_error()),
            _ => Ok(()),
        }
    }

    /// Номер, ядро, которому он принадлежит, и быстрота: у процессоров с большими и малыми ядрами она разная.
    fn cores() -> Vec<(usize, u8, u8)> {
        const ONE: usize = size_of::<SYSTEM_CPU_SET_INFORMATION>();
        let mut len = 0;
        unsafe { GetSystemCpuSetInformation(null_mut(), 0, &mut len, GetCurrentProcess(), 0) };
        let mut b = vec![0u8; len as usize];
        if unsafe { GetSystemCpuSetInformation(b.as_mut_ptr().cast(), len, &mut len, GetCurrentProcess(), 0) } == 0 {
            return vec![];
        }
        let (mut at, mut out) = (0, vec![]);
        while at + ONE <= b.len() {
            let x: SYSTEM_CPU_SET_INFORMATION = unsafe { b.as_ptr().add(at).cast::<SYSTEM_CPU_SET_INFORMATION>().read_unaligned() };
            let c = unsafe { x.Anonymous.CpuSet };
            if c.Group == 0 {
                out.push((c.LogicalProcessorIndex as usize, c.CoreIndex, c.EfficiencyClass));
            }
            at += (x.Size as usize).max(ONE);
        }
        out
    }

    /// Сначала быстрые ядра, вторые половины — последними, среди равных с конца. Система не рассказала —
    /// считаем, что две половины одного ядра идут подряд.
    pub fn best(all: &[usize]) -> Vec<usize> {
        let know = cores();
        let mut v: Vec<_> = all
            .iter()
            .map(|&i| match know.iter().find(|c| c.0 == i) {
                Some(c) => (know.iter().any(|d| d.1 == c.1 && d.0 < i && all.contains(&d.0)), Reverse(c.2), Reverse(i)),
                None => (i % 2 == 1, Reverse(0), Reverse(i)),
            })
            .collect();
        v.sort_unstable();
        v.into_iter().map(|x| x.2.0).collect()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn limit_and_back() {
        let (had, all) = limit_cores(0).unwrap();
        assert_eq!((had, os::get().unwrap().len()), (all, all));
        assert_eq!(limit_cores(1).unwrap(), (1, all));
        assert_eq!(std::thread::spawn(|| os::get().unwrap().len()).join().unwrap(), 1, "потоки наследуют предел");
        assert_eq!(limit_cores(100_000).unwrap(), (all, all));
        assert_eq!(limit_cores(0).unwrap(), (all, all), "предел снимается");
        assert_eq!(os::get().unwrap().len(), all);
    }

    #[cfg(any(target_os = "linux", target_os = "android"))]
    #[test]
    fn fast_and_whole_cores_first() {
        let root = std::env::temp_dir().join(format!("ts-cores-{}", std::process::id()));
        let put = |i: usize, twins: &str, speed: &str| {
            for (f, text) in [("topology/thread_siblings_list", twins), ("cpufreq/cpuinfo_max_freq", speed)] {
                let p = root.join(format!("cpu{i}/{f}"));
                std::fs::create_dir_all(p.parent().unwrap()).unwrap();
                std::fs::write(p, format!("{text}\n")).unwrap();
            }
        };
        assert_eq!(os::order(&[0, 1, 2], &root), [2, 1, 0], "система ничего не рассказала");
        for (i, twins, speed) in [(0, "0-1", "3000"), (1, "0-1", "3000"), (2, "2-3", "3000"), (3, "2-3", "3000"), (4, "4", "2000")] {
            put(i, twins, speed);
        }
        assert_eq!(os::order(&[0, 1, 2, 3, 4], &root), [2, 0, 4, 3, 1]);
        assert_eq!(os::order(&[1, 4], &root), [1, 4], "первая половина ядра нам не досталась");
        std::fs::remove_dir_all(root).unwrap();
    }
}
