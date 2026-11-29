//! Brilho do monitor da barra clicada: monitor externo por DDC/CI (o código 0x10 direto, que
//! funciona até em monitores que não informam as capacidades) e tela do notebook pelo WMI.
//! As chamadas são lentas (dezenas de ms), então tudo roda em outra thread: a leitura avisa a
//! topbar com `control::WM_UPDATE` e a escrita aplica só o valor mais recente enquanto o
//! usuário arrasta.

use std::sync::atomic::{AtomicBool, AtomicI32, AtomicIsize, AtomicU32, Ordering};

use windows::Win32::Devices::Display::{
    DestroyPhysicalMonitors, GetMonitorBrightness, GetNumberOfPhysicalMonitorsFromHMONITOR,
    GetPhysicalMonitorsFromHMONITOR, GetVCPFeatureAndVCPFeatureReply, PHYSICAL_MONITOR, SetMonitorBrightness,
    SetVCPFeature,
};
use windows::Win32::Foundation::{HANDLE, HWND, LPARAM, POINT, WPARAM};
use windows::Win32::Graphics::Gdi::{HMONITOR, MONITOR_DEFAULTTONEAREST, MonitorFromPoint};
use windows::Win32::UI::WindowsAndMessaging::{GetCursorPos, PostMessageW};

/// Brilho atual em %; -1 = não lido ou sem suporte (o slider some).
static LEVEL: AtomicI32 = AtomicI32::new(-1);
/// Faixa do monitor: (mínimo, máximo).
static MIN: AtomicU32 = AtomicU32::new(0);
static MAX: AtomicU32 = AtomicU32::new(100);
/// Valor (%) esperando para ser aplicado; -1 = nada.
static TARGET: AtomicI32 = AtomicI32::new(-1);
static APPLYING: AtomicBool = AtomicBool::new(false);
/// Monitor (HMONITOR) cujo brilho a Central controla: o da barra onde ela foi aberta.
static MONITOR: AtomicIsize = AtomicIsize::new(0);
/// Como esse monitor aceita brilho: 0 = não aceita, 1 = DDC/CI (externo), 2 = WMI (notebook).
static WAY: AtomicU32 = AtomicU32::new(0);

const VCP_BRIGHTNESS: u8 = 0x10;

/// Brilho da tela do notebook pelo WMI: lê (`set` = None) ou muda (0..100).
fn wmi(set: Option<u8>) -> Option<u32> {
    use windows::Win32::System::Com::{
        CLSCTX_INPROC_SERVER, COINIT_MULTITHREADED, CoCreateInstance, CoInitializeEx, CoSetProxyBlanket, EOAC_NONE,
        RPC_C_AUTHN_LEVEL_CALL, RPC_C_IMP_LEVEL_IMPERSONATE,
    };
    use windows::Win32::System::Rpc::{RPC_C_AUTHN_WINNT, RPC_C_AUTHZ_NONE};
    use windows::Win32::System::Wmi::{
        IWbemClassObject, IWbemLocator, WBEM_FLAG_FORWARD_ONLY, WBEM_FLAG_RETURN_IMMEDIATELY, WBEM_GENERIC_FLAG_TYPE,
        WBEM_INFINITE, WbemLocator,
    };
    use windows::Win32::System::Variant::{VARIANT, VT_BSTR, VT_I4, VT_UI1, VT_UI4};
    use windows::core::{BSTR, w};
    let num = |vt, val: u32| unsafe {
        let mut v = VARIANT::default();
        (*v.Anonymous.Anonymous).vt = vt;
        if vt == VT_UI1 {
            (*v.Anonymous.Anonymous).Anonymous.bVal = val as u8;
        } else {
            (*v.Anonymous.Anonymous).Anonymous.ulVal = val;
        }
        v
    };
    unsafe {
        let _ = CoInitializeEx(None, COINIT_MULTITHREADED);
        let loc: IWbemLocator = CoCreateInstance(&WbemLocator, None, CLSCTX_INPROC_SERVER).ok()?;
        let svc = loc
            .ConnectServer(&BSTR::from("ROOT\\WMI"), &BSTR::new(), &BSTR::new(), &BSTR::new(), 0, &BSTR::new(), None)
            .ok()?;
        CoSetProxyBlanket(&svc, RPC_C_AUTHN_WINNT, RPC_C_AUTHZ_NONE, None, RPC_C_AUTHN_LEVEL_CALL, RPC_C_IMP_LEVEL_IMPERSONATE, None, EOAC_NONE)
            .ok()?;
        let flags = WBEM_GENERIC_FLAG_TYPE(WBEM_FLAG_FORWARD_ONLY.0 | WBEM_FLAG_RETURN_IMMEDIATELY.0);
        let first = |class: &str| -> Option<IWbemClassObject> {
            let q = BSTR::from(format!("SELECT * FROM {class} WHERE Active=TRUE"));
            let en = svc.ExecQuery(&BSTR::from("WQL"), &q, flags, None).ok()?;
            let mut objs = [None];
            let mut n = 0u32;
            let _ = en.Next(WBEM_INFINITE, &mut objs, &mut n);
            objs[0].take()
        };
        match set {
            None => {
                let obj = first("WmiMonitorBrightness")?;
                let mut v = VARIANT::default();
                obj.Get(w!("CurrentBrightness"), 0, &mut v, None, None).ok()?;
                let a = &v.Anonymous.Anonymous;
                match a.vt {
                    VT_UI1 => Some(a.Anonymous.bVal as u32),
                    VT_UI4 | VT_I4 => Some(a.Anonymous.ulVal),
                    _ => None,
                }
            }
            Some(level) => {
                let obj = first("WmiMonitorBrightnessMethods")?;
                let mut path = VARIANT::default();
                obj.Get(w!("__PATH"), 0, &mut path, None, None).ok()?;
                if path.Anonymous.Anonymous.vt != VT_BSTR {
                    return None;
                }
                let path: BSTR = (*path.Anonymous.Anonymous.Anonymous.bstrVal).clone();
                let mut class = None;
                svc.GetObject(&BSTR::from("WmiMonitorBrightnessMethods"), WBEM_GENERIC_FLAG_TYPE(0), None, Some(&mut class), None).ok()?;
                let class: IWbemClassObject = class?;
                let mut sig = None;
                class.GetMethod(w!("WmiSetBrightness"), 0, &mut sig, std::ptr::null_mut()).ok()?;
                let input = sig?.SpawnInstance(0).ok()?;
                let timeout = num(VT_I4, 0);
                let value = num(VT_UI1, level as u32);
                input.Put(w!("Timeout"), 0, &timeout, 0).ok()?;
                input.Put(w!("Brightness"), 0, &value, 0).ok()?;
                svc.ExecMethod(&path, &BSTR::from("WmiSetBrightness"), WBEM_GENERIC_FLAG_TYPE(0), None, &input, None, None).ok()?;
                Some(level as u32)
            }
        }
    }
}

/// Brilho atual (0..1), se o monitor aceita DDC/CI.
pub fn level() -> Option<f32> {
    let v = LEVEL.load(Ordering::Acquire);
    (v >= 0).then(|| v as f32 / 100.0)
}

/// Chama `f` com o primeiro monitor físico do monitor escolhido em `refresh`.
fn with_monitor<R>(f: impl FnOnce(HANDLE) -> R) -> Option<R> {
    unsafe {
        let mon = HMONITOR(MONITOR.load(Ordering::Acquire) as _);
        let mut n = 0;
        GetNumberOfPhysicalMonitorsFromHMONITOR(mon, &mut n).ok()?;
        let mut list = vec![PHYSICAL_MONITOR::default(); n.max(1) as usize];
        GetPhysicalMonitorsFromHMONITOR(mon, &mut list).ok()?;
        let r = f(list[0].hPhysicalMonitor);
        let _ = DestroyPhysicalMonitors(&list);
        Some(r)
    }
}

/// Relê o brilho em segundo plano e avisa a topbar.
/// O monitor é o que está sob o mouse: a Central acabou de ser aberta pela barra dele.
pub fn refresh() {
    let mut pt = POINT::default();
    unsafe {
        let _ = GetCursorPos(&mut pt);
        let mon = MonitorFromPoint(pt, MONITOR_DEFAULTTONEAREST).0 as isize;
        // Outro monitor: o valor guardado não vale para ele.
        if MONITOR.swap(mon, Ordering::AcqRel) != mon {
            LEVEL.store(-1, Ordering::Release);
        }
    }
    let hwnd = crate::topbar::hwnd().0 as isize;
    std::thread::spawn(move || {
        // DDC/CI pelo código 0x10; sem ele, a leitura de alto nível; sem as duas, o WMI
        // (tela do notebook).
        let ddc = with_monitor(|h| {
            let (mut cur, mut max) = (0u32, 0u32);
            if unsafe { GetVCPFeatureAndVCPFeatureReply(h, VCP_BRIGHTNESS, None, &mut cur, Some(&mut max)) } != 0 && max > 0 {
                return Some((0, cur, max));
            }
            let (mut min, mut cur, mut max) = (0, 0, 0);
            (unsafe { GetMonitorBrightness(h, &mut min, &mut cur, &mut max) } != 0 && max > min).then_some((min, cur, max))
        })
        .flatten();
        let pct = match ddc {
            Some((min, cur, max)) => {
                WAY.store(1, Ordering::Release);
                MIN.store(min, Ordering::Release);
                MAX.store(max, Ordering::Release);
                ((cur.saturating_sub(min) * 100) / (max - min)).min(100) as i32
            }
            None => match wmi(None) {
                Some(v) => {
                    WAY.store(2, Ordering::Release);
                    v.min(100) as i32
                }
                None => {
                    WAY.store(0, Ordering::Release);
                    -1
                }
            },
        };
        LEVEL.store(pct, Ordering::Release);
        unsafe {
            let _ = PostMessageW(Some(HWND(hwnd as _)), crate::control::WM_UPDATE, WPARAM(0), LPARAM(0));
        }
    });
}

/// Novo brilho (0..1): aparece na hora; a thread aplica o último valor pedido.
pub fn set(v: f32) {
    let pct = (v.clamp(0.0, 1.0) * 100.0).round() as i32;
    LEVEL.store(pct, Ordering::Release);
    TARGET.store(pct, Ordering::Release);
    if APPLYING.swap(true, Ordering::AcqRel) {
        return;
    }
    std::thread::spawn(|| {
        loop {
            let t = TARGET.swap(-1, Ordering::AcqRel);
            if t < 0 {
                APPLYING.store(false, Ordering::Release);
                // Pedido que chegou depois de soltar a vez: continua se ninguém pegou.
                if TARGET.load(Ordering::Acquire) < 0 || APPLYING.swap(true, Ordering::AcqRel) {
                    break;
                }
                continue;
            }
            if WAY.load(Ordering::Acquire) == 2 {
                let _ = wmi(Some(t as u8));
                continue;
            }
            let (min, max) = (MIN.load(Ordering::Acquire), MAX.load(Ordering::Acquire));
            let value = min + (max - min) * t as u32 / 100;
            with_monitor(|h| unsafe {
                if SetVCPFeature(h, VCP_BRIGHTNESS, value) == 0 {
                    SetMonitorBrightness(h, value);
                }
            });
        }
    });
}
