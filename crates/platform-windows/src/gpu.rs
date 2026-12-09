//! Uso de la GPU, de los contadores de rendimiento «GPU Engine» (los mismos
//! que enseña el Administrador de tareas).

use std::collections::HashMap;
use std::sync::Mutex;
use std::time::{Duration, Instant};
use windows::Win32::System::Performance::*;
use windows::core::w;

/// Consulta abierta de los contadores: el uso es una tasa entre dos lecturas.
struct Query {
    query: PDH_HQUERY,
    counter: PDH_HCOUNTER,
    collected: Instant,
    /// El último uso calculado.
    last: Option<f32>,
}

// SAFETY: los identificadores de PDH se pueden usar desde cualquier hilo; aquí
// sólo se tocan con el candado de `QUERY` tomado.
unsafe impl Send for Query {}

static QUERY: Mutex<Option<Query>> = Mutex::new(None);

/// Lo mínimo entre dos lecturas para que la tasa tenga sentido.
const MIN_INTERVAL: Duration = Duration::from_millis(500);

/// Uso (%) de la GPU más cargada del sistema. `None` si Windows no lo informa
/// o todavía no hay dos lecturas (la primera llamada sólo abre los contadores).
/// No espera: llamada más a menudo que `MIN_INTERVAL`, repite el último valor.
pub fn utilization() -> Option<f32> {
    let mut shared = QUERY.lock().unwrap_or_else(|e| e.into_inner());
    let Some(query) = shared.as_mut() else {
        *shared = open();
        return None;
    };
    if query.collected.elapsed() < MIN_INTERVAL {
        return query.last;
    }
    // SAFETY: consulta abierta por `open` y protegida por el candado.
    let engines = unsafe {
        if PdhCollectQueryData(query.query) != 0 {
            return None;
        }
        query.collected = Instant::now();
        read(query.counter)?
    };
    query.last = busiest(engines.iter().map(|(name, value)| (name.as_str(), *value)));
    query.last
}

fn open() -> Option<Query> {
    let (mut query, mut counter) = (PDH_HQUERY::default(), PDH_HCOUNTER::default());
    // SAFETY: los punteros de salida apuntan a locales; la ruta es una constante.
    unsafe {
        if PdhOpenQueryW(None, 0, &mut query) != 0 {
            return None;
        }
        // En inglés: el nombre del contador no depende del idioma de Windows.
        let added = PdhAddEnglishCounterW(query, w!("\\GPU Engine(*)\\Utilization Percentage"), 0, &mut counter);
        if added != 0 || PdhCollectQueryData(query) != 0 {
            let _ = PdhCloseQuery(query);
            return None;
        }
    }
    Some(Query { query, counter, collected: Instant::now(), last: None })
}

/// El valor de cada instancia del contador (un motor de GPU usado por un proceso).
unsafe fn read(counter: PDH_HCOUNTER) -> Option<Vec<(String, f64)>> {
    let (mut bytes, mut count) = (0u32, 0u32);
    // SAFETY: la primera llamada sólo pide el tamaño; la segunda escribe en un
    // búfer de ese tamaño, alineado a 8 bytes, del que luego se leen `count`
    // elementos cuyos nombres apuntan dentro del propio búfer.
    unsafe {
        let status = PdhGetFormattedCounterArrayW(counter, PDH_FMT_DOUBLE, &mut bytes, &mut count, None);
        if status != PDH_MORE_DATA || bytes == 0 {
            return None;
        }
        let mut buffer = vec![0u64; (bytes as usize).div_ceil(8)];
        let items = buffer.as_mut_ptr().cast::<PDH_FMT_COUNTERVALUE_ITEM_W>();
        if PdhGetFormattedCounterArrayW(counter, PDH_FMT_DOUBLE, &mut bytes, &mut count, Some(items)) != 0 {
            return None;
        }
        let values = (0..count as usize)
            .map(|i| &*items.add(i))
            .filter(|item| item.FmtValue.CStatus == 0 && !item.szName.is_null())
            .map(|item| (item.szName.to_string().unwrap_or_default(), item.FmtValue.Anonymous.doubleValue))
            .collect();
        Some(values)
    }
}

/// El uso del motor más cargado. Cada instancia se llama
/// «pid_1234_luid_0x…_0x…_phys_0_eng_3_engtype_3D»: el uso de un motor es la
/// suma de lo que le piden todos los procesos, y el de la GPU, el de su motor
/// más ocupado (así lo calcula el Administrador de tareas).
fn busiest<'a>(instances: impl Iterator<Item = (&'a str, f64)>) -> Option<f32> {
    let mut engines: HashMap<&str, f64> = HashMap::new();
    for (name, value) in instances {
        let Some(from) = name.find("luid_") else { continue };
        let engine = &name[from..];
        // Sin el tipo de motor, que no distingue un motor de otro.
        let engine = engine.find("_engtype_").map_or(engine, |end| &engine[..end]);
        *engines.entry(engine).or_default() += value.max(0.0);
    }
    engines.values().copied().reduce(f64::max).map(|usage| usage.clamp(0.0, 100.0) as f32)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn adds_processes_per_engine_and_takes_the_busiest() {
        let instances = [
            ("pid_10_luid_0x00000000_0x0000C1F3_phys_0_eng_0_engtype_3D", 30.0),
            ("pid_20_luid_0x00000000_0x0000C1F3_phys_0_eng_0_engtype_3D", 25.5),
            ("pid_10_luid_0x00000000_0x0000C1F3_phys_0_eng_5_engtype_VideoEncode", 40.0),
            ("pid_30_luid_0x00000000_0x0000AAAA_phys_0_eng_0_engtype_3D", 12.0),
            ("otra cosa", 99.0),
        ];
        assert_eq!(busiest(instances.into_iter()), Some(55.5));
        assert_eq!(busiest([("pid_1_luid_0x0_0x1_phys_0_eng_0_engtype_3D", 250.0)].into_iter()), Some(100.0));
        assert_eq!(busiest(std::iter::empty()), None);
    }

    #[test]
    fn reads_the_system_gpu_usage() {
        assert_eq!(utilization(), None, "la primera llamada sólo abre los contadores");
        std::thread::sleep(MIN_INTERVAL + Duration::from_millis(600));
        // En un equipo sin GPU (o sin contadores) no hay nada que leer.
        let Some(usage) = utilization() else { return };
        assert!((0.0..=100.0).contains(&usage));
        assert_eq!(utilization(), Some(usage), "demasiado pronto: repite el valor");
        println!("uso de GPU: {usage:.1} %");
    }
}
