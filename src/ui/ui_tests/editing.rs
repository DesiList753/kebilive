//! Deshacer y rehacer, copiar y pegar, y columnas redimensionables del panel inferior.

use super::{frame, open, test_config};
use crate::config::{Config, KeyBinding, MouseAction, MouseBinding, Row, SourceKind};
use crate::ui::main_view::{Shell, hotkey_notice};
use crate::ui::settings;
use gpui_kit::component::WindowExt as _;
use gpui_kit::{AppContext as _, Bounds, TestAppContext, WindowBounds, WindowOptions, px, size};

#[gpui_kit::test]
fn undo_and_redo_canvas_scene_and_source_edits(cx: &mut TestAppContext) {
    let (handle, main) = open(cx);
    main.update(cx, |m, cx| {
        let first = m.config.active_scene;
        assert!(!m.can_undo());
        let id = m.add_source("Color".into(), SourceKind::Color { rgb: 0x112233 }, cx);
        m.fit_to_canvas(id, cx); // Parte de «añadir»: no es un paso aparte.
        m.test_drag((960., 540.), (1060., 640.), false, cx);
        m.source_mut(id).unwrap().visible = false;
        m.scene_changed(cx);

        m.undo(cx);
        assert!(m.source(id).unwrap().visible);
        m.undo(cx);
        assert_eq!(m.source(id).unwrap().x, 0., "deshace el arrastre en el lienzo");
        assert_eq!(m.selected, Some(id), "selecciona lo que ha cambiado");
        m.undo(cx);
        assert!(m.source(id).is_none(), "deshace añadir la fuente");
        assert!(!m.can_undo());

        m.redo(cx);
        m.redo(cx);
        m.redo(cx);
        assert!(!m.can_redo());
        let s = m.source(id).unwrap();
        assert_eq!((s.x, s.visible), (100., false));

        // Escenas: crear y renombrar.
        m.add_scene(cx);
        let second = m.config.active_scene;
        m.rename_scene("Pantalla completa".into(), cx);
        m.undo(cx);
        assert_eq!(m.config.active_scene().name, "Escena 2");
        m.undo(cx);
        assert_eq!(m.config.scenes.len(), 1);
        assert_eq!(m.config.active_scene, first, "vuelve a la escena que había");
        m.redo(cx);
        assert_eq!(m.config.active_scene, second);
    });
    cx.update_window(handle, |_, window, cx| frame(window, cx)).unwrap();
}

#[gpui_kit::test]
fn copy_and_paste_sources_and_scenes(cx: &mut TestAppContext) {
    let (handle, main) = open(cx);
    cx.update_window(handle, |_, window, cx| {
        main.update(cx, |m, cx| {
            let first = m.config.active_scene;
            let id = m.add_source("Color".into(), SourceKind::Color { rgb: 0x112233 }, cx);
            assert!(!m.has_clip());

            m.copy_source(id, window, cx);
            m.paste(cx);
            let sources = &m.config.active_scene().sources;
            assert_eq!(sources.len(), 2);
            let copy = &sources[1];
            assert_ne!(copy.id, id);
            assert_eq!(copy.name, "Color (copia)");
            assert_eq!((copy.x, copy.y), (24., 24.), "desplazada para que se vea");
            assert_eq!(m.selected, Some(copy.id));
            let original_ids = [id, copy.id];

            m.copy_scene(first, window, cx);
            m.paste(cx);
            assert_eq!(m.config.scenes.len(), 2);
            assert_ne!(m.config.active_scene, first);
            let pasted = m.config.active_scene();
            assert_eq!(pasted.name, "Escena (copia)");
            assert_eq!(pasted.sources.len(), 2);
            assert!(pasted.sources.iter().all(|s| !original_ids.contains(&s.id)), "ids nuevos");
            assert_ne!(pasted.sources[0].id, pasted.sources[1].id);

            // Pegar también se deshace.
            m.undo(cx);
            assert_eq!(m.config.scenes.len(), 1);
            assert_eq!(m.config.active_scene, first);
            m.undo(cx);
            assert_eq!(m.config.active_scene().sources.len(), 1);
        });
    })
    .unwrap();
    cx.update_window(handle, |_, window, cx| frame(window, cx)).unwrap();
}

#[gpui_kit::test]
fn dock_columns_resize_and_are_remembered(cx: &mut TestAppContext) {
    cx.update(|cx| {
        gpui_kit::init(cx);
        cx.set_reduce_motion(true);
    });
    let mut config = test_config();
    config.ui.dock_columns = vec![260., 300., 300., 300., 220.];
    let (handle, shell) = cx
        .update(|cx| {
            let bounds = Bounds::centered(None, size(px(1320.), px(860.)), cx);
            let options = WindowOptions { window_bounds: Some(WindowBounds::Windowed(bounds)), ..Default::default() };
            gpui_kit::open_window(options, cx, |window, cx| cx.new(|cx| Shell::new(config, window, cx)))
        })
        .expect("open window");
    for _ in 0..2 {
        cx.update_window(handle, |_, window, cx| frame(window, cx)).unwrap();
    }
    let (main, columns) = shell.read_with(cx, |shell, cx| (shell.main().clone(), shell.dock_columns(cx)));

    // Se restauran los anchos guardados: las columnas fijas tal cual y el resto llena la ventana.
    let sizes: Vec<f32> = columns.read_with(cx, |c, _| c.sizes().iter().map(|w| f32::from(*w)).collect());
    assert_eq!(sizes.len(), 5);
    assert_eq!((sizes[0], sizes[4]), (260., 220.), "{sizes:?}");
    assert!((sizes.iter().sum::<f32>() - (1320. - 8.)).abs() <= 1., "{sizes:?}");
    assert!((sizes[1] - sizes[2]).abs() <= 1. && (sizes[2] - sizes[3]).abs() <= 1., "{sizes:?}");

    // Arrastrar un divisor guarda los anchos; los mínimos se respetan.
    cx.update_window(handle, |_, window, cx| {
        columns.update(cx, |c, cx| c.resize_panel(0, px(320.), window, cx));
    })
    .unwrap();
    let saved = main.read_with(cx, |m, _| m.config.ui.dock_columns.clone());
    assert_eq!(saved[0], 320., "{saved:?}");
    cx.update_window(handle, |_, window, cx| {
        columns.update(cx, |c, cx| c.resize_panel(0, px(20.), window, cx));
        frame(window, cx);
    })
    .unwrap();
    let saved = main.read_with(cx, |m, _| m.config.ui.dock_columns.clone());
    assert_eq!(saved[0], 140., "{saved:?}");
    main.update(cx, |m, _| m.engine.shutdown());
}

#[gpui_kit::test]
fn mouse_buttons_are_learned_and_run_their_action(cx: &mut TestAppContext) {
    let (_, main) = open(cx);
    main.update(cx, |m, cx| {
        let first = m.config.active_scene;
        // Sin asignar, un botón no hace nada.
        m.mouse_button_pressed(4, cx);
        assert!(m.config.mouse_buttons.is_empty());

        m.learn_mouse_button(true, cx);
        m.mouse_button_pressed(4, cx);
        assert!(!m.mouse_learning, "se asigna el primer botón que se pulsa");
        assert_eq!(m.config.mouse_buttons, vec![MouseBinding { button: 4, action: MouseAction::NextScene }]);
        assert_eq!(m.config.active_scene, first, "asignarlo no lo ejecuta");

        m.mouse_button_pressed(4, cx);
        assert_eq!(m.config.active_scene, first, "con una sola escena no cambia");
        m.add_scene(cx);
        let second = m.config.active_scene;
        m.add_scene(cx);
        let third = m.config.active_scene;
        m.mouse_button_pressed(4, cx);
        assert_eq!(m.config.active_scene, first, "de la última vuelve a la primera");

        m.set_mouse_action(4, MouseAction::PreviousScene, cx);
        m.mouse_button_pressed(4, cx);
        assert_eq!(m.config.active_scene, third, "de la primera va a la última");

        m.set_mouse_action(4, MouseAction::LastScene, cx);
        m.run_mouse_action(MouseAction::Scene(second), cx);
        m.mouse_button_pressed(4, cx);
        assert_eq!(m.config.active_scene, third, "vuelve a la de antes");
        m.mouse_button_pressed(4, cx);
        assert_eq!(m.config.active_scene, second, "y otra vez alterna");

        let muted = m.config.audio.mic_muted;
        m.set_mouse_action(4, MouseAction::ToggleMic, cx);
        m.mouse_button_pressed(4, cx);
        assert_eq!(m.config.audio.mic_muted, !muted);

        // Un botón ya asignado no se duplica al volver a asignarlo.
        m.learn_mouse_button(true, cx);
        m.mouse_button_pressed(4, cx);
        assert_eq!(m.config.mouse_buttons.len(), 1);
        assert_eq!(m.config.audio.mic_muted, !muted, "mientras se asigna, no ejecuta su acción");

        m.remove_mouse_button(4, cx);
        assert!(m.config.mouse_buttons.is_empty());
    });
}

#[gpui_kit::test]
fn sources_reorder_by_dragging_them_in_the_list(cx: &mut TestAppContext) {
    let (handle, main) = open(cx);
    let ids = main.update(cx, |m, cx| {
        ["Fondo", "Cámara", "Título"].map(|name| m.add_source(name.into(), SourceKind::Color { rgb: 0 }, cx))
    });
    let order = |main: &gpui_kit::Entity<crate::ui::main_view::MainView>, cx: &mut gpui_kit::VisualTestContext| {
        main.read_with(cx, |m, _| m.config.active_scene().sources.iter().map(|s| s.id).collect::<Vec<_>>())
    };
    let mut cx = gpui_kit::VisualTestContext::from_window(handle, cx);
    let drag = |cx: &mut gpui_kit::VisualTestContext, from: usize, to: usize| {
        drag_row(cx, format!("source-row-{from}").leak(), format!("source-row-{to}").leak());
    };
    let [fondo, camara, titulo] = ids;
    // La lista muestra delante lo último: «Título», «Cámara», «Fondo».
    drag(&mut cx, 2, 0);
    assert_eq!(order(&main, &mut cx), [camara, titulo, fondo], "«Fondo» sube y queda delante");
    drag(&mut cx, 0, 1);
    assert_eq!(order(&main, &mut cx), [camara, fondo, titulo], "y baja un puesto");
    main.update(&mut cx, |m, cx| {
        assert_eq!(m.selected, Some(fondo), "queda elegida la que se arrastra");
        m.undo(cx);
        assert_eq!(m.config.active_scene().sources.iter().map(|s| s.id).collect::<Vec<_>>(), [camara, titulo, fondo]);
        m.engine.shutdown();
    });
}

/// Arrastra una fila de la lista de fuentes hasta otra (por sus selectores).
fn drag_row(cx: &mut gpui_kit::VisualTestContext, from: &'static str, to: &'static str) {
    cx.update(frame);
    let (start, end) = (cx.debug_bounds(from).expect("la fila").center(), cx.debug_bounds(to).expect("la fila").center());
    let none = gpui_kit::Modifiers::none();
    cx.simulate_mouse_down(start, gpui_kit::MouseButton::Left, none);
    for step in 1..=4 {
        let t = step as f32 / 4.;
        let at = gpui_kit::point(start.x, start.y + (end.y - start.y) * t);
        cx.simulate_mouse_move(at, gpui_kit::MouseButton::Left, none);
    }
    cx.simulate_mouse_up(end, gpui_kit::MouseButton::Left, none);
}

#[gpui_kit::test]
fn sources_are_organised_in_folders(cx: &mut TestAppContext) {
    let (handle, main) = open(cx);
    let [fondo, juego, camara, marco] = main.update(cx, |m, cx| {
        ["Fondo", "Juego", "Cámara", "Marco"].map(|name| m.add_source(name.into(), SourceKind::Color { rgb: 0 }, cx))
    });
    let mut cx = gpui_kit::VisualTestContext::from_window(handle, cx);
    // Lo que enseña la lista, de arriba abajo.
    let list = |cx: &mut gpui_kit::VisualTestContext| {
        main.read_with(cx, |m, _| {
            let text = |row| match row {
                Row::Folder { folder, count } => format!("[{} {count}]", folder.name),
                Row::Source { source, inside } => format!("{}{}", if inside { "·" } else { "" }, source.name),
            };
            m.config.active_scene().rows().into_iter().map(text).collect::<Vec<_>>().join(" ")
        })
    };
    let folder = main.update(&mut cx, |m, cx| {
        let folder = m.add_folder(Some(juego), cx);
        assert_eq!((m.selected, m.selected_folder()), (None, Some(folder)), "queda elegida la carpeta nueva");
        m.move_to_folder(camara, Some(folder), cx);
        assert_eq!((m.selected, m.selected_folder()), (Some(camara), None));
        folder
    });
    assert_eq!(list(&mut cx), "Marco [Carpeta 1 2] ·Cámara ·Juego Fondo");

    // Clic en la cabecera: se elige la carpeta, no una fuente.
    cx.update(frame);
    let header = cx.debug_bounds("folder-row-1").expect("la cabecera de la carpeta").center();
    cx.simulate_click(header, gpui_kit::Modifiers::none());
    main.update(&mut cx, |m, cx| {
        assert_eq!((m.selected, m.selected_folder()), (None, Some(folder)));

        // El ojo de la carpeta oculta las suyas, y al volver respeta la que ya estaba oculta.
        m.edit_source(juego, |s| s.visible = false);
        m.scene_changed(cx);
        m.toggle_folder_shown(folder, cx);
        assert!(!m.source(camara).unwrap().visible && m.source(marco).unwrap().visible);
        m.toggle_folder_shown(folder, cx);
        assert!(m.source(camara).unwrap().visible && !m.source(juego).unwrap().visible);

        // El candado bloquea todas, y se deshace de una vez.
        m.toggle_folder_locked(folder, cx);
        assert!(m.source(camara).unwrap().locked && m.source(juego).unwrap().locked && !m.source(fondo).unwrap().locked);
        m.undo(cx);
        assert!(!m.source(camara).unwrap().locked && !m.source(juego).unwrap().locked);

        // Plegarla esconde sus filas.
        m.fold_folder(folder, cx);
    });
    assert_eq!(list(&mut cx), "Marco [Carpeta 1 2] Fondo");

    // Una fuente soltada en la cabecera entra en la carpeta.
    drag_row(&mut cx, "source-row-0", "folder-row-1");
    assert_eq!(list(&mut cx), "[Carpeta 1 3] Fondo");
    main.update(&mut cx, |m, cx| m.fold_folder(folder, cx));
    assert_eq!(list(&mut cx), "[Carpeta 1 3] ·Marco ·Cámara ·Juego Fondo");

    // Arrastrar la cabecera mueve la carpeta entera.
    drag_row(&mut cx, "folder-row-0", "source-row-4");
    assert_eq!(list(&mut cx), "Fondo [Carpeta 1 3] ·Marco ·Cámara ·Juego");
    main.read_with(&cx, |m, _| assert_eq!((m.selected, m.selected_folder()), (None, Some(folder))));

    // Soltada sobre una fuente de la carpeta, entra en su sitio.
    drag_row(&mut cx, "source-row-0", "source-row-3");
    assert_eq!(list(&mut cx), "[Carpeta 1 4] ·Marco ·Cámara ·Fondo ·Juego");
    main.update(&mut cx, |m, cx| {
        // Plegar no es un paso de deshacer: lo último deshecho es el arrastre.
        m.fold_folder(folder, cx);
        m.undo(cx);
        assert!(m.config.active_scene().folder(folder).unwrap().collapsed, "y sigue plegada");
        m.fold_folder(folder, cx);
    });
    assert_eq!(list(&mut cx), "Fondo [Carpeta 1 3] ·Marco ·Cámara ·Juego");

    main.update(&mut cx, |m, cx| m.move_to_folder(marco, None, cx));
    assert_eq!(list(&mut cx), "Fondo Marco [Carpeta 1 2] ·Cámara ·Juego");

    // Borrar la carpeta se lleva sus fuentes; desagruparla las deja.
    main.update(&mut cx, |m, cx| {
        m.focus_folder(folder, cx);
        m.delete_folder(folder, cx);
        assert_eq!(m.selected_folder(), None);
    });
    assert_eq!(list(&mut cx), "Fondo Marco");
    main.update(&mut cx, |m, cx| {
        m.undo(cx);
        m.dissolve_folder(folder, cx);
    });
    assert_eq!(list(&mut cx), "Fondo Marco Cámara Juego");
    main.update(&mut cx, |m, _| m.engine.shutdown());
}

#[gpui_kit::test]
fn keyboard_shortcuts_are_learned_and_run_their_action(cx: &mut TestAppContext) {
    const CTRL_F5: (u8, u32) = (2, 0x74);
    let mut config = test_config();
    config.output.record_dir = Config::path().parent().unwrap().to_string_lossy().into_owned();
    let (handle, shell) = super::open_shell(cx, config);
    let main = shell.read_with(cx, |shell, _| shell.main().clone());
    main.update(cx, |m, cx| {
        // Sin esperar una combinación, la que llegue no se asigna.
        m.key_learned(Some(CTRL_F5), cx);
        assert!(m.config.hotkeys.is_empty());
        // Escape deja de esperar sin asignar nada.
        m.learn_key(true, cx);
        m.key_learned(None, cx);
        assert!(!m.key_learning && m.config.hotkeys.is_empty());

        m.learn_key(true, cx);
        m.key_learned(Some(CTRL_F5), cx);
        assert!(!m.key_learning);
        assert_eq!(m.config.hotkeys, vec![KeyBinding { mods: 2, key: 0x74, action: MouseAction::NextScene }]);
        // La misma combinación no se asigna dos veces.
        m.learn_key(true, cx);
        m.key_learned(Some(CTRL_F5), cx);
        assert_eq!(m.config.hotkeys.len(), 1);
        assert_eq!(m.key_action(CTRL_F5), Some(MouseAction::NextScene));
        assert_eq!(m.key_action((0, 0x74)), None);

        m.set_key_action(CTRL_F5, MouseAction::ToggleRecord, cx);
        assert_eq!(m.key_action(CTRL_F5), Some(MouseAction::ToggleRecord));
        m.add_scene(cx);
    });
    assert_eq!(settings::key_combo_name((2 | 4, 0x74)), "Ctrl + Mayús + F5");
    assert_eq!(settings::key_combo_name((1 | 8, 0x41)), "Alt + Win + A");

    // Un atajo cambia de escena, como un botón del ratón…
    let scene = main.read_with(cx, |m, _| m.config.active_scene);
    cx.update_window(handle, |_, window, cx| {
        shell.update(cx, |shell, cx| shell.run_action(MouseAction::NextScene, window, cx));
    })
    .unwrap();
    assert_ne!(main.read_with(cx, |m, _| m.config.active_scene), scene);
    // … y además graba y deja de grabar.
    for recording in [true, false] {
        cx.update_window(handle, |_, window, cx| {
            shell.update(cx, |shell, cx| shell.run_action(MouseAction::ToggleRecord, window, cx));
        })
        .unwrap();
        assert_eq!(main.read_with(cx, |m, _| m.engine.is_recording()), recording);
    }
    // Sin icono junto al reloj la ventana no se oculta: no habría cómo volver.
    cx.update_window(handle, |_, window, cx| {
        shell.update(cx, |shell, cx| shell.run_action(MouseAction::ToggleWindow, window, cx));
    })
    .unwrap();

    // Lo que se avisa junto al reloj.
    assert_eq!(hotkey_notice(true, false, true, false), "Retransmisión iniciada.");
    assert_eq!(hotkey_notice(true, true, false, false), "Retransmisión detenida.");
    assert!(hotkey_notice(true, false, false, true).contains("revisar"));
    assert!(hotkey_notice(true, false, false, false).contains("No se pudo"));
    assert_eq!(hotkey_notice(false, false, true, false), "Grabación iniciada.");
    assert_eq!(hotkey_notice(false, true, false, false), "Grabación guardada.");
    assert!(hotkey_notice(false, false, false, false).contains("No se pudo"));

    // Ajustes → General los enseña, también el que Windows no dejó registrar.
    cx.update_window(handle, |_, window, cx| {
        main.update(cx, |m, cx| {
            m.set_keys_rejected(vec![CTRL_F5], cx);
            settings::open_tab(m, 5, window, cx);
            m.learn_key(true, cx);
        });
        frame(window, cx);
    })
    .unwrap();
    // Mientras se espera la combinación, Escape no cierra Ajustes.
    cx.simulate_keystrokes(handle, "escape");
    cx.update_window(handle, |_, window, cx| {
        frame(window, cx);
        assert!(window.has_active_dialog(cx));
        main.update(cx, |m, cx| m.learn_key(false, cx));
        frame(window, cx);
    })
    .unwrap();
    cx.simulate_keystrokes(handle, "escape");
    cx.update_window(handle, |_, window, cx| {
        frame(window, cx);
        assert!(!window.has_active_dialog(cx), "sin esperar nada, Escape cierra Ajustes");
    })
    .unwrap();

    main.update(cx, |m, cx| {
        m.remove_key(CTRL_F5, cx);
        assert!(m.config.hotkeys.is_empty() && m.keys_rejected.is_empty());
        m.engine.shutdown();
    });
}

#[gpui_kit::test]
fn scenes_follow_a_program_opening_and_closing(cx: &mut TestAppContext) {
    let (handle, main) = open(cx);
    let names = |list: &[&str]| -> Vec<String> { list.iter().map(|name| name.to_string()).collect() };
    main.update(cx, |m, cx| {
        let lobby = m.config.active_scene;
        m.add_scene(cx);
        let game = m.config.active_scene;
        m.run_mouse_action(MouseAction::Scene(lobby), cx);

        m.add_auto_scene("League of Legends", cx);
        m.add_auto_scene("league of legends", cx);
        assert_eq!(m.config.auto_scenes.len(), 1, "el mismo programa no se añade dos veces");
        m.edit_auto_scene("League of Legends", cx, |rule| (rule.on_open, rule.on_close) = (Some(game), Some(lobby)));
        let asked = names(&["league of legends"]);
        let (open, closed) = (asked.clone(), Vec::new());

        // La primera vez sólo se anota: una partida que ya estaba abierta no «se abre».
        m.programs_seen(asked.clone(), open.clone(), cx);
        assert_eq!(m.config.active_scene, lobby);
        // Al cerrarse y al abrirse, cada una a su escena; sin cambios, nada.
        m.programs_seen(asked.clone(), closed.clone(), cx);
        assert_eq!(m.config.active_scene, lobby);
        m.programs_seen(asked.clone(), open.clone(), cx);
        assert_eq!(m.config.active_scene, game);
        m.run_mouse_action(MouseAction::Scene(lobby), cx);
        m.programs_seen(asked.clone(), open.clone(), cx);
        assert_eq!(m.config.active_scene, lobby, "sigue abierta: no vuelve a cambiar");
        m.run_mouse_action(MouseAction::Scene(game), cx);
        m.programs_seen(asked.clone(), closed.clone(), cx);
        assert_eq!(m.config.active_scene, lobby);

        // Apagada, la regla no hace nada.
        m.edit_auto_scene("League of Legends", cx, |rule| rule.enabled = false);
        m.programs_seen(asked.clone(), open.clone(), cx);
        assert_eq!(m.config.active_scene, lobby);
        m.edit_auto_scene("League of Legends", cx, |rule| rule.enabled = true);
        m.programs_seen(asked.clone(), closed.clone(), cx);

        // «Sólo en directo o grabando»: sin directo, no cambia.
        m.set_auto_scenes_live_only(true, cx);
        m.programs_seen(asked.clone(), open.clone(), cx);
        assert_eq!(m.config.active_scene, lobby);
        m.set_auto_scenes_live_only(false, cx);
        m.programs_seen(asked.clone(), closed.clone(), cx);

        // Un programa recién añadido que ya estaba abierto tampoco «se abre».
        m.add_auto_scene("Otro", cx);
        m.edit_auto_scene("otro", cx, |rule| rule.on_open = Some(game));
        let both = names(&["league of legends", "otro"]);
        m.programs_seen(both.clone(), names(&["otro"]), cx);
        assert_eq!(m.config.active_scene, lobby);
        m.programs_seen(both.clone(), Vec::new(), cx);
        m.programs_seen(both.clone(), names(&["otro"]), cx);
        assert_eq!(m.config.active_scene, game);

        // Una escena borrada no se puede poner: se queda donde está.
        m.edit_auto_scene("Otro", cx, |rule| rule.on_close = Some(1));
        m.programs_seen(both.clone(), Vec::new(), cx);
        assert_eq!(m.config.active_scene, game);
    });
    // Ajustes → General enseña las reglas.
    cx.update_window(handle, |_, window, cx| {
        main.update(cx, |m, cx| settings::open_tab(m, 5, window, cx));
        frame(window, cx);
        assert!(window.has_active_dialog(cx));
    })
    .unwrap();
    main.update(cx, |m, cx| {
        m.remove_auto_scene("OTRO", cx);
        assert_eq!(m.config.auto_scenes.len(), 1);
        m.engine.shutdown();
    });
}

#[gpui_kit::test]
fn the_instant_replay_is_optional_and_saves_from_the_controls(cx: &mut TestAppContext) {
    let mut config = test_config();
    config.output.record_dir = Config::path().parent().unwrap().join("replay").to_string_lossy().into_owned();
    let (handle, shell) = super::open_shell(cx, config);
    let main = shell.read_with(cx, |shell, _| shell.main().clone());
    let mut cx = gpui_kit::VisualTestContext::from_window(handle, cx);
    let shown = |cx: &mut gpui_kit::VisualTestContext| {
        cx.update(frame);
        cx.debug_bounds("save-replay").is_some()
    };
    // Apagada (lo normal) no hay botón, y pedirla con un atajo sólo avisa.
    assert!(!shown(&mut cx));
    cx.update(|window, cx| shell.update(cx, |shell, cx| shell.run_action(MouseAction::SaveReplay, window, cx)));
    cx.run_until_parked();

    main.update(&mut cx, |m, cx| {
        m.set_replay(Some(true), None, cx);
        assert_eq!(m.config.output.replay_secs(), Some(30));
        m.set_replay(None, Some(120), cx);
        assert_eq!(m.config.output.replay_secs(), Some(120));
    });
    assert!(shown(&mut cx));
    // Sin emitir ni grabar no hay nada guardado: avisa y no crea ningún archivo.
    cx.update(|window, cx| main.update(cx, |m, cx| m.save_replay(window, cx)));
    cx.run_until_parked();
    let dir = main.read_with(&cx, |m, _| m.config.output.record_dir.clone());
    assert!(std::fs::read_dir(&dir).map_or(true, |mut files| files.next().is_none()));
    // Ajustes → Grabación la enseña.
    cx.update(|window, cx| {
        main.update(cx, |m, cx| settings::open_tab(m, 4, window, cx));
        frame(window, cx);
        assert!(window.has_active_dialog(cx));
        window.close_dialog(cx);
    });
    main.update(&mut cx, |m, cx| {
        m.set_replay(Some(false), None, cx);
        assert_eq!(m.config.output.replay_secs(), None);
        assert_eq!(m.config.output.replay_seconds, 120, "apagarla no olvida la duración");
    });
    assert!(!shown(&mut cx));
    main.update(&mut cx, |m, _| m.engine.shutdown());
}
