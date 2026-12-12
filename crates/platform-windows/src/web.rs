//! Páginas web fuera de pantalla con WebView2. La página se dibuja en un visual
//! de composición que no está en ninguna ventana visible, y
//! Windows.Graphics.Capture entrega cada cambio como textura de la GPU, con su
//! transparencia.
//!
//! WebView2 sólo se puede usar desde el hilo que lo crea, y ese hilo tiene que
//! despachar mensajes: cada página tiene el suyo.

use crate::capture::{Running, run_item};
use crate::d3d::{Device, Texture};
use std::os::windows::io::AsRawHandle;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Once, mpsc};
use std::time::{Duration, Instant};
use webview2_com::Microsoft::Web::WebView2::Win32::{
    COREWEBVIEW2_BOUNDS_MODE_USE_RAW_PIXELS, COREWEBVIEW2_COLOR, COREWEBVIEW2_PROCESS_FAILED_KIND,
    COREWEBVIEW2_PROCESS_FAILED_KIND_BROWSER_PROCESS_EXITED, COREWEBVIEW2_PROCESS_FAILED_KIND_RENDER_PROCESS_EXITED,
    COREWEBVIEW2_PROCESS_FAILED_KIND_RENDER_PROCESS_UNRESPONSIVE, CreateCoreWebView2EnvironmentWithOptions,
    ICoreWebView2, ICoreWebView2CompositionController, ICoreWebView2Controller, ICoreWebView2Controller2,
    ICoreWebView2Controller3, ICoreWebView2Environment, ICoreWebView2Environment3, ICoreWebView2EnvironmentOptions,
};
use webview2_com::{
    AddScriptToExecuteOnDocumentCreatedCompletedHandler, CoreWebView2EnvironmentOptions,
    CreateCoreWebView2CompositionControllerCompletedHandler, CreateCoreWebView2EnvironmentCompletedHandler,
    ProcessFailedEventHandler,
};
use windows::Graphics::Capture::GraphicsCaptureItem;
use windows::System::DispatcherQueueController;
use windows::UI::Composition::{Compositor, ContainerVisual};
use windows::Win32::Foundation::{ERROR_FILE_NOT_FOUND, HANDLE, HINSTANCE, HWND, LPARAM, LRESULT, RECT, WPARAM};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::System::Threading::GetThreadId;
use windows::Win32::System::WinRT::{
    CreateDispatcherQueueController, DQTAT_COM_NONE, DQTYPE_THREAD_CURRENT, DispatcherQueueOptions,
    RO_INIT_SINGLETHREADED, RoInitialize, RoUninitialize,
};
use windows::Win32::UI::WindowsAndMessaging::{
    CreateWindowExW, DefWindowProcW, DestroyWindow, DispatchMessageW, GetMessageW, MSG, PM_REMOVE, PeekMessageW,
    PostThreadMessageW, RegisterClassExW, TranslateMessage, WM_NULL, WM_QUIT, WNDCLASSEXW, WS_EX_NOACTIVATE,
    WS_EX_TOOLWINDOW, WS_POPUP,
};
use windows::core::{HSTRING, IUnknown, Interface, PCWSTR, w};
use windows_numerics::Vector2;

/// Argumentos de Chromium. Fuera de pantalla no debe frenar la página por
/// creerla tapada, ni esperar un gesto para reproducir sonido o vídeo (las
/// alertas de los overlays suenan solas).
const BROWSER_ARGUMENTS: &str = "--disable-features=CalculateNativeWinOcclusion \
     --autoplay-policy=no-user-gesture-required --disable-background-timer-throttling \
     --disable-renderer-backgrounding --disable-backgrounding-occluded-windows";

/// Los navegadores (WebView2) que ha lanzado este proceso para sus páginas:
/// de ellos y de sus hijos sale el sonido de las páginas.
pub fn browser_processes() -> Vec<u32> {
    let own = crate::process::current_id();
    crate::process::running()
        .into_iter()
        .filter(|process| process.parent == own && process.name.eq_ignore_ascii_case(crate::process::WEBVIEW_BROWSER))
        .map(|process| process.pid)
        .collect()
}

/// Lo que se espera a que WebView2 arranque antes de darlo por colgado.
const OPEN_TIMEOUT: Duration = Duration::from_secs(30);

const WINDOW_CLASS: PCWSTR = w!("KebiLiveWebHost");

/// Lo que hace falta para abrir una página.
#[derive(Clone, Debug)]
pub struct PageSetup {
    pub url: String,
    /// Tamaño de la página, en píxeles (uno por píxel de CSS).
    pub width: u32,
    pub height: u32,
    /// JavaScript que se ejecuta al terminar de cargar cada documento principal.
    pub user_script: Option<String>,
    /// Carpeta del perfil del navegador (caché, cookies). La misma para todas.
    pub data_dir: PathBuf,
}

/// Página abierta: entrega cada cambio de su imagen hasta que se suelta.
pub struct WebPage {
    thread_id: u32,
    thread: Option<std::thread::JoinHandle<()>>,
    stop: Arc<AtomicBool>,
    awake: Arc<AtomicBool>,
    failed: Arc<AtomicBool>,
}

impl WebPage {
    /// Abre la página y espera a que WebView2 arranque (puede tardar algún
    /// segundo: no llamar desde el hilo de la interfaz). Con cada imagen nueva
    /// se pregunta a `wanted`; si la quiere, se copia y se entrega a `on_frame`
    /// (desde un hilo del sistema), con alfa premultiplicado. Devuelve `None`
    /// si no se pudo abrir (el motivo queda en el registro).
    pub fn open(
        device: &Arc<Device>,
        setup: PageSetup,
        wanted: impl Fn() -> bool + Send + Sync + 'static,
        on_frame: impl Fn(Arc<Texture>) + Send + Sync + 'static,
    ) -> Option<Self> {
        let stop = Arc::new(AtomicBool::new(false));
        let awake = Arc::new(AtomicBool::new(true));
        let failed = Arc::new(AtomicBool::new(false));
        let (ready_tx, ready_rx) = mpsc::channel::<Result<(), String>>();
        let shared = (device.clone(), stop.clone(), awake.clone(), failed.clone());
        let thread = std::thread::Builder::new()
            .name("kebilive-web".into())
            .spawn(move || {
                let (device, stop, awake, failed) = shared;
                // Dormida no se entrega nada: en la generación de Windows 10 (Server 2022)
                // la captura sigue dando imágenes aunque WebView2 esté oculto.
                let wanted = {
                    let awake = awake.clone();
                    move || awake.load(Ordering::Relaxed) && wanted()
                };
                // SAFETY: se empareja con `RoUninitialize` al salir si tuvo éxito.
                let initialized = unsafe { RoInitialize(RO_INIT_SINGLETHREADED) }.is_ok();
                match Host::create(&device, &setup, Arc::new(wanted), Arc::new(on_frame), failed) {
                    Ok(host) => {
                        let _ = ready_tx.send(Ok(()));
                        host.pump(&stop, &awake);
                        host.close();
                    }
                    Err(e) => {
                        let _ = ready_tx.send(Err(e.to_string()));
                    }
                }
                if initialized {
                    // SAFETY: empareja el `RoInitialize` de este hilo; los objetos
                    // de COM y WinRT creados aquí ya se han soltado.
                    unsafe { RoUninitialize() };
                }
            })
            .ok()?;
        // SAFETY: el handle es el del hilo recién creado, vivo mientras lo esté `thread`.
        let thread_id = unsafe { GetThreadId(HANDLE(thread.as_raw_handle())) };
        let mut page = Self { thread_id, thread: Some(thread), stop, awake, failed };
        match ready_rx.recv_timeout(OPEN_TIMEOUT) {
            Ok(Ok(())) => Some(page),
            Ok(Err(e)) => {
                log::warn!("No se pudo abrir la página web: {e}");
                None
            }
            Err(_) => {
                log::warn!("WebView2 no responde al abrir la página web");
                // Colgado no se le puede esperar: se le pide salir y se deja.
                page.ask_to_stop();
                page.thread = None;
                None
            }
        }
    }

    /// Dormida, la página deja de dibujarse y de ejecutar animaciones.
    pub fn set_awake(&self, awake: bool) {
        self.awake.store(awake, Ordering::Relaxed);
        // SAFETY: enviar un mensaje a un hilo es seguro aunque ya no exista.
        let _ = unsafe { PostThreadMessageW(self.thread_id, WM_NULL, WPARAM(0), LPARAM(0)) };
    }

    /// ¿Murió el proceso de la página o se cerró su captura? Hay que abrir otra.
    pub fn has_failed(&self) -> bool {
        self.failed.load(Ordering::Relaxed) || self.thread.as_ref().is_none_or(|thread| thread.is_finished())
    }

    fn ask_to_stop(&self) {
        self.stop.store(true, Ordering::Relaxed);
        // SAFETY: enviar un mensaje a un hilo es seguro aunque ya no exista.
        let _ = unsafe { PostThreadMessageW(self.thread_id, WM_QUIT, WPARAM(0), LPARAM(0)) };
    }
}

impl Drop for WebPage {
    fn drop(&mut self) {
        self.ask_to_stop();
        if let Some(thread) = self.thread.take() {
            let _ = thread.join();
        }
    }
}

/// Ventana que nunca se muestra: WebView2 necesita una de la que colgar.
struct HiddenWindow(HWND);

impl HiddenWindow {
    fn create(width: u32, height: u32) -> windows::core::Result<Self> {
        unsafe extern "system" fn procedure(window: HWND, message: u32, wparam: WPARAM, lparam: LPARAM) -> LRESULT {
            // SAFETY: los argumentos son los que entrega el sistema.
            unsafe { DefWindowProcW(window, message, wparam, lparam) }
        }
        static REGISTERED: Once = Once::new();
        // SAFETY: el módulo es el de este ejecutable; la clase se registra una
        // vez, con una función que vive todo el proceso, y los nombres son
        // cadenas estáticas terminadas en cero.
        unsafe {
            let instance: HINSTANCE = GetModuleHandleW(None)?.into();
            REGISTERED.call_once(|| {
                let class = WNDCLASSEXW {
                    cbSize: size_of::<WNDCLASSEXW>() as u32,
                    lpfnWndProc: Some(procedure),
                    hInstance: instance,
                    lpszClassName: WINDOW_CLASS,
                    ..Default::default()
                };
                RegisterClassExW(&class);
            });
            let window = CreateWindowExW(
                WS_EX_TOOLWINDOW | WS_EX_NOACTIVATE,
                WINDOW_CLASS,
                w!("KebiLive"),
                WS_POPUP,
                0,
                0,
                width as i32,
                height as i32,
                None,
                None,
                Some(instance),
                None,
            )?;
            Ok(Self(window))
        }
    }
}

impl Drop for HiddenWindow {
    fn drop(&mut self) {
        // SAFETY: la ventana la creó este hilo y no se usa después.
        let _ = unsafe { DestroyWindow(self.0) };
    }
}

/// Controlador de la página: al soltarlo se cierra el navegador que la dibuja.
struct Controller(ICoreWebView2Controller);

impl Drop for Controller {
    fn drop(&mut self) {
        // SAFETY: se llama en el hilo que lo creó.
        let _ = unsafe { self.0.Close() };
    }
}

/// Los objetos de una página abierta. Viven en el hilo de la página, en el
/// orden en que se sueltan.
struct Host {
    capture: Running,
    _webview: ICoreWebView2,
    controller: Controller,
    _composition: ICoreWebView2CompositionController,
    _root: ContainerVisual,
    _compositor: Compositor,
    _window: HiddenWindow,
    queue: DispatcherQueueController,
}

impl Host {
    fn create(
        device: &Arc<Device>,
        setup: &PageSetup,
        wanted: Arc<dyn Fn() -> bool + Send + Sync>,
        on_frame: Arc<dyn Fn(Arc<Texture>) + Send + Sync>,
        failed: Arc<AtomicBool>,
    ) -> webview2_com::Result<Self> {
        let (width, height) = (setup.width.clamp(16, 8192), setup.height.clamp(16, 8192));
        let size = Vector2 { X: width as f32, Y: height as f32 };
        let options = DispatcherQueueOptions {
            dwSize: size_of::<DispatcherQueueOptions>() as u32,
            threadType: DQTYPE_THREAD_CURRENT,
            apartmentType: DQTAT_COM_NONE,
        };
        // La composición necesita una cola de mensajes en su hilo.
        // SAFETY: `options` lleva su tamaño y el hilo ya tiene su apartamento.
        let queue = unsafe { CreateDispatcherQueueController(options) }?;
        let window = HiddenWindow::create(width, height)?;
        let compositor = Compositor::new()?;
        let root = compositor.CreateContainerVisual()?;
        root.SetSize(size)?;
        // WebView2 cuelga su contenido de este visual.
        let target = compositor.CreateContainerVisual()?;
        target.SetSize(size)?;
        root.Children()?.InsertAtTop(&target)?;

        let environment = environment(setup)?;
        let composition = composition_controller(&environment, window.0)?;
        let controller = Controller(composition.cast()?);
        // SAFETY: objetos de WebView2 recién creados, usados en su hilo; las
        // cadenas y los punteros viven durante cada llamada.
        let webview = unsafe {
            // Un píxel de CSS por píxel, sea cual sea la escala de la pantalla.
            if let Ok(scaled) = controller.0.cast::<ICoreWebView2Controller3>() {
                scaled.SetShouldDetectMonitorScaleChanges(false)?;
                scaled.SetRasterizationScale(1.0)?;
                scaled.SetBoundsMode(COREWEBVIEW2_BOUNDS_MODE_USE_RAW_PIXELS)?;
            }
            controller.0.SetBounds(RECT { left: 0, top: 0, right: width as i32, bottom: height as i32 })?;
            // Fondo transparente: los overlays se componen sobre la escena.
            if let Ok(painted) = controller.0.cast::<ICoreWebView2Controller2>() {
                painted.SetDefaultBackgroundColor(COREWEBVIEW2_COLOR { A: 0, R: 0, G: 0, B: 0 })?;
            }
            composition.SetRootVisualTarget(&target.cast::<IUnknown>()?)?;
            controller.0.SetIsVisible(true)?;
            let webview = controller.0.CoreWebView2()?;

            let flag = failed.clone();
            let on_failed = ProcessFailedEventHandler::create(Box::new(move |_, args| {
                let mut kind = COREWEBVIEW2_PROCESS_FAILED_KIND::default();
                let known = args.is_some_and(|args| args.ProcessFailedKind(&mut kind).is_ok());
                // Los demás procesos (GPU, utilidades) los relanza WebView2 solo.
                let fatal = [
                    COREWEBVIEW2_PROCESS_FAILED_KIND_BROWSER_PROCESS_EXITED,
                    COREWEBVIEW2_PROCESS_FAILED_KIND_RENDER_PROCESS_EXITED,
                    COREWEBVIEW2_PROCESS_FAILED_KIND_RENDER_PROCESS_UNRESPONSIVE,
                ];
                if !known || fatal.contains(&kind) {
                    flag.store(true, Ordering::Relaxed);
                }
                Ok(())
            }));
            let mut token = 0i64;
            webview.add_ProcessFailed(&on_failed, &mut token)?;

            if let Some(script) = &setup.user_script {
                let (tx, rx) = mpsc::channel();
                let added = AddScriptToExecuteOnDocumentCreatedCompletedHandler::create(Box::new(move |result, _id| {
                    let _ = tx.send(result);
                    Ok(())
                }));
                webview.AddScriptToExecuteOnDocumentCreated(&HSTRING::from(at_document_end(script)), &added)?;
                wait(&rx)??;
            }
            webview.Navigate(&HSTRING::from(setup.url.as_str()))?;
            webview
        };

        let item = GraphicsCaptureItem::CreateFromVisual(&root)?;
        let capture = run_item(device, &item, false, None, wanted, on_frame, failed)?;
        Ok(Self {
            capture,
            _webview: webview,
            controller,
            _composition: composition,
            _root: root,
            _compositor: compositor,
            _window: window,
            queue,
        })
    }

    /// Despacha los mensajes de la página hasta que se pide parar.
    fn pump(&self, stop: &AtomicBool, awake: &AtomicBool) {
        let (mut shown, mut message) = (true, MSG::default());
        loop {
            let wanted = awake.load(Ordering::Relaxed);
            if wanted != shown {
                shown = wanted;
                // SAFETY: el controlador se usa en su hilo.
                let _ = unsafe { self.controller.0.SetIsVisible(wanted) };
            }
            if stop.load(Ordering::Relaxed) {
                break;
            }
            // SAFETY: `message` es válido y los mensajes son de este hilo.
            unsafe {
                if GetMessageW(&mut message, None, 0, 0).0 <= 0 {
                    break;
                }
                let _ = TranslateMessage(&message);
                DispatchMessageW(&message);
            }
        }
    }

    fn close(self) {
        let Self { capture, _webview, controller, _composition, _root, _compositor, _window, queue } = self;
        capture.close();
        drop((_webview, controller, _composition, _root, _compositor, _window));
        // La cola se cierra despachando lo que le quede.
        let Ok(closing) = queue.ShutdownQueueAsync() else { return };
        let deadline = Instant::now() + Duration::from_secs(2);
        let mut message = MSG::default();
        // `Started` es 0.
        while closing.Status().is_ok_and(|status| status.0 == 0) && Instant::now() < deadline {
            // SAFETY: `message` es válido y los mensajes son de este hilo.
            unsafe {
                while PeekMessageW(&mut message, None, 0, 0, PM_REMOVE).as_bool() {
                    let _ = TranslateMessage(&message);
                    DispatchMessageW(&message);
                }
            }
            std::thread::sleep(Duration::from_millis(5));
        }
    }
}

/// Despacha mensajes hasta que llega el resultado de una operación de WebView2
/// (que responde con mensajes a este hilo). Falla si antes se pide salir.
fn wait<T>(result: &mpsc::Receiver<T>) -> webview2_com::Result<T> {
    let mut message = MSG::default();
    loop {
        match result.try_recv() {
            Ok(value) => return Ok(value),
            Err(mpsc::TryRecvError::Disconnected) => return Err(webview2_com::Error::TaskCanceled),
            Err(mpsc::TryRecvError::Empty) => {}
        }
        // SAFETY: `message` es válido y los mensajes son de este hilo.
        unsafe {
            if GetMessageW(&mut message, None, 0, 0).0 <= 0 {
                return Err(webview2_com::Error::TaskCanceled);
            }
            let _ = TranslateMessage(&message);
            DispatchMessageW(&message);
        }
    }
}

fn missing(what: &str) -> webview2_com::Error {
    webview2_com::Error::CallbackError(format!("WebView2 no entregó {what}"))
}

/// El fallo de arrancar el navegador, con su causa más común dicha en claro.
fn not_started(error: windows::core::Error) -> webview2_com::Error {
    if error.code() == ERROR_FILE_NOT_FOUND.to_hresult() {
        return webview2_com::Error::CallbackError(
            "falta WebView2 Runtime (viene con Windows 11 y con Microsoft Edge; se instala desde \
             developer.microsoft.com/microsoft-edge/webview2)"
                .into(),
        );
    }
    error.into()
}

/// El navegador (el WebView2 Runtime instalado) con el perfil de `setup`.
fn environment(setup: &PageSetup) -> webview2_com::Result<ICoreWebView2Environment> {
    let options = CoreWebView2EnvironmentOptions::default();
    // SAFETY: las opciones aún no se han compartido con WebView2.
    unsafe { options.set_additional_browser_arguments(BROWSER_ARGUMENTS.into()) };
    let options: ICoreWebView2EnvironmentOptions = options.into();
    let folder = HSTRING::from(setup.data_dir.as_os_str());
    let (tx, rx) = mpsc::channel();
    let created = CreateCoreWebView2EnvironmentCompletedHandler::create(Box::new(move |result, environment| {
        let _ = tx.send(result.map(|()| environment));
        Ok(())
    }));
    // SAFETY: las cadenas y los objetos viven durante la llamada.
    unsafe { CreateCoreWebView2EnvironmentWithOptions(PCWSTR::null(), &folder, &options, &created) }
        .map_err(not_started)?;
    wait(&rx)?.map_err(not_started)?.ok_or_else(|| missing("el navegador"))
}

/// Una página que se dibuja en un visual de composición en vez de en una ventana.
fn composition_controller(
    environment: &ICoreWebView2Environment,
    window: HWND,
) -> webview2_com::Result<ICoreWebView2CompositionController> {
    let environment: ICoreWebView2Environment3 = environment.cast()?;
    let (tx, rx) = mpsc::channel();
    let created = CreateCoreWebView2CompositionControllerCompletedHandler::create(Box::new(move |result, controller| {
        let _ = tx.send(result.map(|()| controller));
        Ok(())
    }));
    // SAFETY: la ventana es de este hilo y sigue viva.
    unsafe { environment.CreateCoreWebView2CompositionController(window, &created) }?;
    wait(&rx)??.ok_or_else(|| missing("la página"))
}

/// `script` envuelto para ejecutarse sólo en el documento principal y con el
/// documento ya leído (WebView2 lo lanza antes de leerlo, y en cada marco).
fn at_document_end(script: &str) -> String {
    format!(
        "(function(){{if(window.top!==window)return;var run=function(){{{script}\n}};\
         if(document.readyState==='loading'){{document.addEventListener('DOMContentLoaded',run,{{once:true}});}}\
         else{{run();}}}})();"
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn user_scripts_wait_for_the_main_document() {
        let js = at_document_end("go(); // fin");
        assert!(js.starts_with("(function(){if(window.top!==window)return;var run=function(){go(); // fin\n};"), "{js}");
        assert!(js.ends_with("else{run();}})();"), "{js}");
    }

    #[test]
    fn draws_a_page_with_its_transparency() {
        let Some(device) = Device::shared() else { return };
        let (width, height) = (320u32, 240u32);
        // Media página azul (que el script del usuario pinta de rojo), el resto
        // sin fondo, y un punto que parpadea para que la imagen no deje de cambiar.
        let page = "<style>@keyframes blink{from{opacity:0}to{opacity:1}}</style>\
                    <body style='margin:0'><div id='box' style='width:160px;height:240px;background:rgb(0,0,255)'></div>\
                    <div style='position:absolute;right:0;top:0;width:8px;height:8px;background:white;\
                    animation:blink .2s infinite alternate'></div></body>";
        let setup = PageSetup {
            url: format!("data:text/html,{page}"),
            width,
            height,
            user_script: Some("document.getElementById('box').style.background='rgb(255,0,0)';".into()),
            data_dir: std::env::temp_dir().join("kebilive-webview2-test"),
        };
        let (tx, rx) = mpsc::channel();
        let opened = WebPage::open(&device, setup, || true, move |frame| {
            let _ = tx.send(frame);
        });
        // Sin WebView2 Runtime o sin sesión interactiva (CI) no se abre.
        let Some(opened) = opened else { return };
        let deadline = Instant::now() + Duration::from_secs(20);
        let mut seen = None;
        while Instant::now() < deadline {
            let Ok(frame) = rx.recv_timeout(Duration::from_millis(500)) else { continue };
            assert_eq!((frame.width(), frame.height()), (width, height));
            let pixels = frame.read_bgra().unwrap();
            let at = |x: u32, y: u32| {
                let i = ((y * width + x) * 4) as usize;
                [pixels[i], pixels[i + 1], pixels[i + 2], pixels[i + 3]]
            };
            seen = Some((at(80, 120), at(240, 120)));
            // La mitad izquierda es roja y opaca; la derecha, transparente.
            if seen == Some(([0, 0, 255, 255], [0, 0, 0, 0])) {
                break;
            }
        }
        assert_eq!(seen, Some(([0, 0, 255, 255], [0, 0, 0, 0])));
        assert!(!opened.has_failed());

        // Dormida deja de dibujarse; al despertar, sigue.
        opened.set_awake(false);
        std::thread::sleep(Duration::from_millis(500));
        while rx.try_recv().is_ok() {}
        assert!(rx.recv_timeout(Duration::from_millis(700)).is_err(), "dormida no entrega imagen");
        opened.set_awake(true);
        assert!(rx.recv_timeout(Duration::from_secs(5)).is_ok(), "despierta vuelve a entregar imagen");
    }

    /// El sonido de una página sale de un proceso hijo del navegador que esta
    /// aplicación lanza: se captura con el del navegador, también si ese hijo
    /// arranca después (una alerta que suena al rato de abrir la página). Con
    /// el de este proceso no llega.
    #[test]
    fn the_sound_of_a_page_is_captured_with_its_browser() {
        use crate::audio::{AudioCapture, Source, default_render_endpoint};
        use std::sync::Arc;
        use std::sync::atomic::{AtomicUsize, Ordering};
        let Some(device) = Device::shared() else { return };
        if default_render_endpoint().is_none() {
            return;
        }
        // Un tono flojo al cabo de un rato, sin gesto del usuario (como las
        // alertas de un overlay).
        let tone = "setTimeout(function(){const c=new AudioContext();const o=c.createOscillator();                    const g=c.createGain();g.gain.value=0.05;o.connect(g);g.connect(c.destination);o.start();},2500);";
        let setup = PageSetup {
            url: "data:text/html,<body>tono</body>".into(),
            width: 64,
            height: 64,
            user_script: Some(tone.into()),
            data_dir: std::env::temp_dir().join("kebilive-webview2-test"),
        };
        let Some(opened) = WebPage::open(&device, setup, || true, |_| {}) else { return };
        let browsers = browser_processes();
        assert_eq!(browsers.len(), 1, "un navegador para las páginas de este proceso: {browsers:?}");
        let peak = Arc::new(AtomicUsize::new(0));
        let loudest = peak.clone();
        let Some(capture) = AudioCapture::start(Source::Process(browsers[0]), move |block| {
            let top = block.samples.iter().fold(0.0f32, |m, v| m.max(v.abs()));
            loudest.fetch_max((top * 1_000_000.0) as usize, Ordering::Relaxed);
        }) else {
            // Un Windows anterior al 10 2004 no captura por proceso.
            return;
        };
        let deadline = Instant::now() + Duration::from_secs(20);
        while Instant::now() < deadline && peak.load(Ordering::Relaxed) < 10_000 {
            std::thread::sleep(Duration::from_millis(100));
        }
        drop(opened);
        drop(capture);
        let peak = peak.load(Ordering::Relaxed) as f32 / 1_000_000.0;
        assert!((0.01..0.2).contains(&peak), "el tono de la página llegó con pico {peak}");
    }
}
