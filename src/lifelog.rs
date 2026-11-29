//! Diário curto de início, saída e travamentos (`vida.log` na pasta do dock), sempre ligado
//! e com no máximo ~200 linhas: quando o dock não abre com o Windows ou cai, dá para saber
//! por quê.

use std::io::Write;

use windows::Win32::Foundation::HMODULE;

const EXCEPTION_CONTINUE_SEARCH: i32 = 0;
use windows::Win32::System::Diagnostics::Debug::{
    EXCEPTION_POINTERS, RtlCaptureStackBackTrace, SetUnhandledExceptionFilter,
};
use windows::Win32::System::LibraryLoader::{
    GET_MODULE_HANDLE_EX_FLAG_FROM_ADDRESS, GET_MODULE_HANDLE_EX_FLAG_UNCHANGED_REFCOUNT, GetModuleFileNameW,
    GetModuleHandleExW,
};
use windows::Win32::System::SystemInformation::GetTickCount64;
use windows::core::PCWSTR;

fn path() -> std::path::PathBuf {
    crate::apps::config_path().with_file_name("vida.log")
}

/// Uma linha com data e hora local e há quanto tempo o Windows ligou.
pub fn line(msg: &str) {
    let t = unsafe { windows::Win32::System::SystemInformation::GetLocalTime() };
    let up = unsafe { GetTickCount64() } / 1000;
    let text = format!(
        "{:04}-{:02}-{:02} {:02}:{:02}:{:02} [pid {} · Windows ligado há {} min] {msg}\n",
        t.wYear,
        t.wMonth,
        t.wDay,
        t.wHour,
        t.wMinute,
        t.wSecond,
        std::process::id(),
        up / 60
    );
    let p = path();
    // Guarda só o fim do arquivo.
    if std::fs::metadata(&p).is_ok_and(|m| m.len() > 24_000)
        && let Ok(old) = std::fs::read_to_string(&p)
    {
        let keep: Vec<&str> = old.lines().rev().take(120).collect();
        let tail: String = keep.into_iter().rev().map(|l| format!("{l}\n")).collect();
        let _ = std::fs::write(&p, tail);
    }
    if let Ok(mut f) = std::fs::OpenOptions::new().create(true).append(true).open(&p) {
        let _ = f.write_all(text.as_bytes());
    }
}

/// Módulo e deslocamento de um endereço ("ntdll.dll+0x75427").
fn where_is(addr: usize) -> String {
    unsafe {
        let mut m = HMODULE::default();
        let flags = GET_MODULE_HANDLE_EX_FLAG_FROM_ADDRESS | GET_MODULE_HANDLE_EX_FLAG_UNCHANGED_REFCOUNT;
        if GetModuleHandleExW(flags, PCWSTR(addr as *const u16), &mut m).is_err() {
            return format!("0x{addr:X}");
        }
        let mut buf = [0u16; 260];
        let n = GetModuleFileNameW(Some(m), &mut buf) as usize;
        let full = String::from_utf16_lossy(&buf[..n]);
        let name = full.rsplit('\\').next().unwrap_or(&full).to_string();
        format!("{name}+0x{:X}", addr - m.0 as usize)
    }
}

unsafe extern "system" fn on_crash(info: *const EXCEPTION_POINTERS) -> i32 {
    unsafe {
        let (code, at) = info
            .as_ref()
            .and_then(|i| i.ExceptionRecord.as_ref())
            .map(|r| (r.ExceptionCode.0 as u32, r.ExceptionAddress as usize))
            .unwrap_or((0, 0));
        let mut frames = [std::ptr::null_mut(); 40];
        let n = RtlCaptureStackBackTrace(0, &mut frames, None) as usize;
        let stack: Vec<String> = frames[..n].iter().map(|&f| where_is(f as usize)).collect();
        let thread = std::thread::current().name().unwrap_or("?").to_string();
        line(&format!("TRAVOU: código 0x{code:08X} em {} (thread {thread})\n    pilha: {}", where_is(at), stack.join(" < ")));
    }
    EXCEPTION_CONTINUE_SEARCH
}

/// Liga o registro de travamentos (o Windows ainda mostra/relata o erro normalmente).
pub fn install() {
    unsafe {
        SetUnhandledExceptionFilter(Some(on_crash));
    }
    let prev = std::panic::take_hook();
    std::panic::set_hook(Box::new(move |p| {
        line(&format!("PÂNICO: {p}"));
        prev(p);
    }));
}
