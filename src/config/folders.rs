//! Carpetas para ordenar las fuentes de una escena.
//!
//! Una carpeta no cambia lo que sale en el directo: agrupa fuentes en la lista
//! para plegarlas, moverlas, ocultarlas o bloquearlas de una vez. Sus fuentes
//! van siempre seguidas en el orden de pintado (`Scene::sources`), así la lista
//! enseña el orden real. Ocultar o bloquear una carpeta cambia sus fuentes, que
//! siguen siendo lo único que mira el motor.

use super::{Canvas, Scene, Source, new_id};
use serde::{Deserialize, Serialize};
use std::ops::Range;

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Folder {
    pub id: u64,
    pub name: String,
    /// Plegada: la lista no enseña sus fuentes.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub collapsed: bool,
    /// Fuentes que se veían en el lienzo principal cuando se ocultó la carpeta
    /// entera: son las que vuelven al mostrarla (las que ya estaban ocultas
    /// siguen ocultas).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub shown_before: Vec<u64>,
    /// Lo mismo, en el lienzo vertical.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub shown_before_vertical: Vec<u64>,
}

impl Folder {
    pub fn new(name: impl Into<String>) -> Self {
        Self { id: new_id(), name: name.into(), collapsed: false, shown_before: Vec::new(), shown_before_vertical: Vec::new() }
    }

    fn remembered(&mut self, canvas: Canvas) -> &mut Vec<u64> {
        match canvas {
            Canvas::Main => &mut self.shown_before,
            Canvas::Vertical => &mut self.shown_before_vertical,
        }
    }
}

/// Una fila de la lista de fuentes.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Row<'a> {
    /// La cabecera de una carpeta, con cuántas fuentes tiene.
    Folder { folder: &'a Folder, count: usize },
    /// Una fuente; `inside`, dentro de una carpeta.
    Source { source: &'a Source, inside: bool },
}

/// Dónde se suelta lo que se arrastra en la lista.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Spot {
    Source(u64),
    Folder(u64),
}

fn set_shown(source: &mut Source, canvas: Canvas, shown: bool) {
    let mut view = source.view(canvas);
    view.visible = shown;
    source.apply_view(canvas, view);
}

impl Scene {
    pub fn folder(&self, id: u64) -> Option<&Folder> {
        self.folders.iter().find(|f| f.id == id)
    }

    pub fn folder_mut(&mut self, id: u64) -> Option<&mut Folder> {
        self.folders.iter_mut().find(|f| f.id == id)
    }

    /// La carpeta de una fuente.
    pub fn folder_of(&self, source: u64) -> Option<u64> {
        self.sources.iter().find(|s| s.id == source).and_then(|s| s.folder)
    }

    fn members(&self, folder: u64) -> impl Iterator<Item = &Source> {
        self.sources.iter().filter(move |s| s.folder == Some(folder))
    }

    fn members_mut(&mut self, folder: u64) -> impl Iterator<Item = &mut Source> {
        self.sources.iter_mut().filter(move |s| s.folder == Some(folder))
    }

    /// El tramo de `sources` que ocupan las fuentes de una carpeta (van seguidas).
    fn block(&self, folder: u64) -> Option<Range<usize>> {
        let start = self.sources.iter().position(|s| s.folder == Some(folder))?;
        let len = self.sources[start..].iter().take_while(|s| s.folder == Some(folder)).count();
        Some(start..start + len)
    }

    /// Lo que se mueve junto con la fuente de `index`: su carpeta entera o ella sola.
    fn unit(&self, index: usize) -> Range<usize> {
        self.sources[index].folder.and_then(|folder| self.block(folder)).unwrap_or(index..index + 1)
    }

    /// Lleva el tramo `block` al sitio de `target`: delante si venía de detrás
    /// y detrás si venía de delante.
    fn move_block(&mut self, block: Range<usize>, target: Range<usize>) -> bool {
        if block.is_empty() || (block.start < target.end && target.start < block.end) {
            return false;
        }
        let at = if block.start < target.start { target.end - block.len() } else { target.start };
        let moving: Vec<Source> = self.sources.drain(block).collect();
        self.sources.splice(at..at, moving);
        true
    }

    /// Deja las carpetas coherentes: sin fuentes que apunten a una que no
    /// existe y con las de cada carpeta seguidas (donde está la de más atrás).
    /// Lo que ya lo está no se toca.
    pub fn normalize_folders(&mut self) {
        let mut seen = Vec::with_capacity(self.folders.len());
        self.folders.retain(|folder| !seen.contains(&folder.id) && {
            seen.push(folder.id);
            true
        });
        for source in &mut self.sources {
            if source.folder.is_some_and(|folder| !seen.contains(&folder)) {
                source.folder = None;
            }
        }
        let together = seen.iter().all(|&folder| match self.block(folder) {
            Some(block) => block.len() == self.members(folder).count(),
            None => true,
        });
        if together {
            return;
        }
        let mut old: Vec<Option<Source>> = std::mem::take(&mut self.sources).into_iter().map(Some).collect();
        for index in 0..old.len() {
            let Some(source) = old[index].take() else { continue };
            let folder = source.folder;
            self.sources.push(source);
            if folder.is_some() {
                for later in &mut old[index + 1..] {
                    if later.as_ref().is_some_and(|s| s.folder == folder) {
                        self.sources.extend(later.take());
                    }
                }
            }
        }
    }

    /// Crea una carpeta. Con `with`, mete en ella esa fuente, que no cambia de sitio.
    pub fn add_folder(&mut self, name: impl Into<String>, with: Option<u64>) -> u64 {
        let folder = Folder::new(name);
        let id = folder.id;
        self.folders.push(folder);
        if let Some(source) = with {
            self.set_folder(source, Some(id));
        }
        id
    }

    /// Mete la fuente en una carpeta (delante de las que ya tiene) o la saca
    /// (`None`: queda justo delante de la carpeta que deja).
    pub fn set_folder(&mut self, source: u64, folder: Option<u64>) -> bool {
        let Some(from) = self.sources.iter().position(|s| s.id == source) else { return false };
        let current = self.sources[from].folder;
        if current == folder || folder.is_some_and(|id| self.folder(id).is_none()) {
            return false;
        }
        let mut moved = self.sources.remove(from);
        moved.folder = folder;
        // A una carpeta vacía: delante de la que deja. Sin ninguna de las dos
        // (la vacía, o la que se queda vacía), no se mueve.
        let block = |id: Option<u64>| id.and_then(|id| self.block(id));
        let at = block(folder).or_else(|| block(current)).map_or(from, |block| block.end);
        self.sources.insert(at, moved);
        true
    }

    /// Da ids nuevos a las fuentes y a las carpetas: para la copia de una escena.
    pub fn renew_ids(&mut self) {
        let mut renewed = std::collections::HashMap::new();
        for source in &mut self.sources {
            let id = new_id();
            renewed.insert(source.id, id);
            source.id = id;
        }
        for folder in &mut self.folders {
            let id = new_id();
            for source in self.sources.iter_mut().filter(|s| s.folder == Some(folder.id)) {
                source.folder = Some(id);
            }
            folder.id = id;
            for shown in folder.shown_before.iter_mut().chain(&mut folder.shown_before_vertical) {
                *shown = renewed.get(shown).copied().unwrap_or(*shown);
            }
        }
    }

    /// Deshace la carpeta: sus fuentes se quedan donde están, sueltas.
    pub fn dissolve_folder(&mut self, id: u64) -> bool {
        let existed = self.folder(id).is_some();
        self.folders.retain(|f| f.id != id);
        self.members_mut(id).for_each(|source| source.folder = None);
        existed
    }

    /// Borra la carpeta con todas sus fuentes.
    pub fn remove_folder(&mut self, id: u64) -> bool {
        let existed = self.folder(id).is_some();
        self.folders.retain(|f| f.id != id);
        self.sources.retain(|s| s.folder != Some(id));
        existed
    }

    /// Suelta la fuente `id` sobre otra fuente (se pone en su sitio y entra en
    /// su carpeta, o sale de la suya si la otra está suelta) o sobre una
    /// carpeta (entra en ella). Devuelve si ha cambiado algo.
    pub fn drop_source(&mut self, id: u64, onto: Spot) -> bool {
        match onto {
            Spot::Folder(folder) => self.set_folder(id, Some(folder)),
            Spot::Source(onto) => {
                let find = |id| self.sources.iter().position(|s| s.id == id);
                let (Some(from), Some(to)) = (find(id), find(onto)) else { return false };
                if from == to {
                    return false;
                }
                let folder = self.sources[to].folder;
                let mut source = self.sources.remove(from);
                source.folder = folder;
                self.sources.insert(to, source);
                true
            }
        }
    }

    /// Suelta la carpeta entera sobre una fuente o sobre otra carpeta: se pone
    /// en su sitio (delante si venía de detrás y detrás si venía de delante).
    /// Sobre una fuente de otra carpeta, en el sitio de esa carpeta.
    pub fn drop_folder(&mut self, id: u64, onto: Spot) -> bool {
        let Some(block) = self.block(id) else { return false };
        let target = match onto {
            Spot::Folder(other) => self.block(other),
            Spot::Source(source) => self.sources.iter().position(|s| s.id == source).map(|index| self.unit(index)),
        };
        target.is_some_and(|target| self.move_block(block, target))
    }

    /// Un paso hacia delante (`delta` > 0) o hacia atrás. Al llegar a una
    /// carpeta abierta entra en ella, la recorre y sale por el otro lado; una
    /// plegada la salta entera.
    pub fn step_source(&mut self, id: u64, delta: i32) -> bool {
        let Some(index) = self.sources.iter().position(|s| s.id == id) else { return false };
        let neighbor = if delta > 0 { index + 1 } else { index.wrapping_sub(1) };
        let beyond = self.sources.get(neighbor).map(|next| next.folder);
        match (self.sources[index].folder, beyond) {
            (Some(folder), Some(Some(next))) if folder == next => self.sources.swap(index, neighbor),
            // En el borde de su carpeta: sale por ese lado, sin cambiar de sitio.
            (Some(_), _) => self.sources[index].folder = None,
            (None, None) => return false,
            (None, Some(Some(next))) if !self.folder(next).is_some_and(|f| f.collapsed) => {
                self.sources[index].folder = Some(next);
            }
            (None, Some(_)) => {
                let unit = self.unit(neighbor);
                return self.move_block(index..index + 1, unit);
            }
        }
        true
    }

    /// Un paso de la carpeta entera hacia delante (`delta` > 0) o hacia atrás.
    pub fn step_folder(&mut self, id: u64, delta: i32) -> bool {
        let Some(block) = self.block(id) else { return false };
        let neighbor = if delta > 0 { block.end } else { block.start.wrapping_sub(1) };
        if neighbor >= self.sources.len() {
            return false;
        }
        let unit = self.unit(neighbor);
        self.move_block(block, unit)
    }

    /// ¿Se ve alguna fuente de la carpeta en `canvas`?
    pub fn folder_shown(&self, id: u64, canvas: Canvas) -> bool {
        self.members(id).any(|s| s.layout(canvas).visible)
    }

    /// Oculta todas las fuentes de la carpeta en `canvas`, recordando cuáles
    /// se veían, o vuelve a mostrar ésas (todas, si no se recuerda ninguna).
    pub fn show_folder(&mut self, id: u64, canvas: Canvas, show: bool) -> bool {
        if self.folder(id).is_none() || self.members(id).next().is_none() {
            return false;
        }
        if show {
            let remembered = self.folder_mut(id).map(|f| std::mem::take(f.remembered(canvas))).unwrap_or_default();
            let known = self.members(id).any(|s| remembered.contains(&s.id));
            for source in self.members_mut(id) {
                if !known || remembered.contains(&source.id) {
                    set_shown(source, canvas, true);
                }
            }
        } else {
            let shown: Vec<u64> = self.members(id).filter(|s| s.layout(canvas).visible).map(|s| s.id).collect();
            self.members_mut(id).for_each(|source| set_shown(source, canvas, false));
            if let Some(folder) = self.folder_mut(id) {
                *folder.remembered(canvas) = shown;
            }
        }
        true
    }

    /// ¿Están bloqueadas todas las fuentes de la carpeta?
    pub fn folder_locked(&self, id: u64) -> bool {
        self.members(id).next().is_some() && self.members(id).all(|s| s.locked)
    }

    /// Bloquea o desbloquea la posición de todas las fuentes de la carpeta.
    pub fn lock_folder(&mut self, id: u64, locked: bool) -> bool {
        let mut changed = false;
        for source in self.members_mut(id) {
            changed |= source.locked != locked;
            source.locked = locked;
        }
        changed
    }

    /// Las filas de la lista de fuentes, de delante hacia atrás: cada carpeta,
    /// con las suyas debajo salvo que esté plegada. Las carpetas vacías, arriba.
    pub fn rows(&self) -> Vec<Row<'_>> {
        let mut rows = Vec::with_capacity(self.sources.len() + self.folders.len());
        for folder in &self.folders {
            if self.members(folder.id).next().is_none() {
                rows.push(Row::Folder { folder, count: 0 });
            }
        }
        let mut open: Option<u64> = None;
        for source in self.sources.iter().rev() {
            let folder = source.folder.and_then(|id| self.folder(id));
            if let Some(folder) = folder
                && open != Some(folder.id)
            {
                rows.push(Row::Folder { folder, count: self.members(folder.id).count() });
            }
            open = folder.map(|f| f.id);
            if !folder.is_some_and(|f| f.collapsed) {
                rows.push(Row::Source { source, inside: folder.is_some() });
            }
        }
        rows
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::SourceKind;

    /// Una escena con las fuentes 1…n (la 1, al fondo).
    fn scene(n: u64) -> Scene {
        let mut scene = Scene::new("Prueba");
        for id in 1..=n {
            let mut source = Source::new(format!("F{id}"), SourceKind::Color { rgb: 0 }, (1920, 1080));
            source.id = id;
            scene.sources.push(source);
        }
        scene
    }

    /// El orden de pintado, con la carpeta de cada fuente: `3`, o `2a` si está en la carpeta «a».
    fn order(scene: &Scene) -> String {
        let label = |s: &Source| match s.folder.and_then(|id| scene.folder(id)) {
            Some(folder) => format!("{}{}", s.id, folder.name),
            None => s.id.to_string(),
        };
        scene.sources.iter().map(label).collect::<Vec<_>>().join(" ")
    }

    fn rows(scene: &Scene) -> String {
        let text = |row: Row| match row {
            Row::Folder { folder, count } => format!("[{} {count}]", folder.name),
            Row::Source { source, inside } => format!("{}{}", if inside { "·" } else { "" }, source.id),
        };
        scene.rows().into_iter().map(text).collect::<Vec<_>>().join(" ")
    }

    #[test]
    fn sources_join_and_leave_a_folder_next_to_it() {
        let mut scene = scene(5);
        // Con una fuente: se queda donde estaba.
        let a = scene.add_folder("a", Some(2));
        assert_eq!(order(&scene), "1 2a 3 4 5");
        // Las siguientes entran delante de las que ya tiene.
        assert!(scene.set_folder(5, Some(a)));
        assert!(scene.set_folder(1, Some(a)));
        assert_eq!(order(&scene), "2a 5a 1a 3 4");
        assert_eq!(scene.folder_of(5), Some(a));
        // Al salir queda justo delante de la carpeta.
        assert!(scene.set_folder(2, None));
        assert_eq!(order(&scene), "5a 1a 2 3 4");
        // Sin cambio, o a una carpeta que no existe, no pasa nada.
        assert!(!scene.set_folder(2, None) && !scene.set_folder(5, Some(a)) && !scene.set_folder(3, Some(999)) && !scene.set_folder(99, Some(a)));
        // La última en salir, y la primera en entrar en una vacía, no se mueven.
        assert!(scene.set_folder(5, None) && scene.set_folder(1, None));
        assert_eq!(order(&scene), "1 5 2 3 4");
        assert!(scene.set_folder(3, Some(a)));
        assert_eq!(order(&scene), "1 5 2 3a 4");
        // De una carpeta a otra vacía: sale delante de la que deja.
        scene.set_folder(2, Some(a));
        let b = scene.add_folder("b", Some(3));
        assert_eq!(order(&scene), "1 5 2a 3b 4");
        scene.set_folder(5, Some(a));
        scene.set_folder(1, Some(a));
        assert_eq!(order(&scene), "2a 5a 1a 3b 4");
        let c = scene.add_folder("c", Some(5));
        assert_eq!(order(&scene), "2a 1a 5c 3b 4");
        assert_eq!((scene.folder_of(5), scene.folder_of(3), scene.folder_of(4)), (Some(c), Some(b), None));
    }

    #[test]
    fn a_copied_scene_gets_its_own_ids() {
        let mut scene = scene(3);
        let a = scene.add_folder("a", Some(2));
        scene.set_folder(3, Some(a));
        scene.show_folder(a, Canvas::Main, false);
        let mut copy = scene.clone();
        copy.renew_ids();
        let folder = &copy.folders[0];
        assert_ne!(folder.id, a);
        assert!(copy.sources.iter().all(|s| !(1..=3).contains(&s.id)));
        assert_eq!(copy.sources.iter().map(|s| s.folder).collect::<Vec<_>>(), [None, Some(folder.id), Some(folder.id)]);
        // Lo que recordaba para volver a mostrar apunta a las fuentes de la copia.
        assert_eq!(folder.shown_before, [copy.sources[1].id, copy.sources[2].id]);
    }

    #[test]
    fn the_list_shows_folders_with_their_sources_below() {
        let mut scene = scene(5);
        let a = scene.add_folder("a", Some(2));
        scene.set_folder(3, Some(a));
        let empty = scene.add_folder("vacía", None);
        // De delante hacia atrás; la vacía, arriba.
        assert_eq!(rows(&scene), "[vacía 0] 5 4 [a 2] ·3 ·2 1");
        scene.folder_mut(a).unwrap().collapsed = true;
        assert_eq!(rows(&scene), "[vacía 0] 5 4 [a 2] 1");
        // Dos carpetas seguidas no se confunden.
        scene.set_folder(4, Some(empty));
        assert_eq!(rows(&scene), "5 [vacía 1] ·4 [a 2] 1");
    }

    #[test]
    fn dropping_moves_sources_and_whole_folders() {
        let mut scene = scene(6);
        let a = scene.add_folder("a", Some(2));
        scene.set_folder(3, Some(a));
        let b = scene.add_folder("b", Some(5));
        assert_eq!(order(&scene), "1 2a 3a 4 5b 6");
        // Una fuente sobre otra de una carpeta: entra en ella, en su sitio.
        assert!(scene.drop_source(6, Spot::Source(2)));
        assert_eq!(order(&scene), "1 6a 2a 3a 4 5b");
        // Sobre una suelta: sale de la carpeta.
        assert!(scene.drop_source(6, Spot::Source(4)));
        assert_eq!(order(&scene), "1 2a 3a 4 6 5b");
        // Sobre la cabecera de una carpeta: entra, delante.
        assert!(scene.drop_source(1, Spot::Folder(b)));
        assert_eq!(order(&scene), "2a 3a 4 6 5b 1b");
        assert!(!scene.drop_source(4, Spot::Source(4)) && !scene.drop_source(4, Spot::Source(99)));
        // La carpeta entera sobre una fuente suelta de más adelante: pasa a estar delante de ella.
        assert!(scene.drop_folder(a, Spot::Source(6)));
        assert_eq!(order(&scene), "4 6 2a 3a 5b 1b");
        // Sobre otra carpeta (o una fuente suya): al otro lado de esa carpeta entera.
        assert!(scene.drop_folder(a, Spot::Source(1)));
        assert_eq!(order(&scene), "4 6 5b 1b 2a 3a");
        assert!(scene.drop_folder(a, Spot::Folder(b)));
        assert_eq!(order(&scene), "4 6 2a 3a 5b 1b");
        // Sobre sí misma, nada.
        assert!(!scene.drop_folder(a, Spot::Source(3)) && !scene.drop_folder(a, Spot::Folder(a)));
    }

    #[test]
    fn the_arrows_walk_through_folders() {
        let mut scene = scene(5);
        let a = scene.add_folder("a", Some(2));
        scene.set_folder(3, Some(a));
        assert_eq!(order(&scene), "1 2a 3a 4 5");
        // Una suelta entra en la carpeta por donde llega, la recorre y sale por el otro lado.
        for expected in ["1a 2a 3a 4 5", "2a 1a 3a 4 5", "2a 3a 1a 4 5", "2a 3a 1 4 5"] {
            assert!(scene.step_source(1, 1));
            assert_eq!(order(&scene), expected);
        }
        assert!(!scene.step_source(5, 1), "ya está delante del todo");
        // Plegada, se salta entera.
        scene.folder_mut(a).unwrap().collapsed = true;
        assert!(scene.step_source(1, -1));
        assert_eq!(order(&scene), "1 2a 3a 4 5");
        assert!(!scene.step_source(1, -1) && !scene.step_source(99, 1));
        // La carpeta entera.
        assert!(scene.step_folder(a, 1));
        assert_eq!(order(&scene), "1 4 2a 3a 5");
        assert!(scene.step_folder(a, 1) && !scene.step_folder(a, 1));
        assert_eq!(order(&scene), "1 4 5 2a 3a");
        // La última de la lista también sale de su carpeta.
        assert!(scene.step_source(3, 1));
        assert_eq!(order(&scene), "1 4 5 2a 3");
        scene.set_folder(3, Some(a));
        // Y sobre otra carpeta.
        let b = scene.add_folder("b", Some(4));
        scene.set_folder(5, Some(b));
        assert_eq!(order(&scene), "1 4b 5b 2a 3a");
        assert!(scene.step_folder(a, -1));
        assert_eq!(order(&scene), "1 2a 3a 4b 5b");
        assert!(scene.step_folder(a, -1) && !scene.step_folder(a, -1));
        assert_eq!(order(&scene), "2a 3a 1 4b 5b");
    }

    #[test]
    fn hiding_a_folder_remembers_what_was_showing() {
        let mut scene = scene(4);
        let a = scene.add_folder("a", Some(1));
        scene.set_folder(2, Some(a));
        scene.set_folder(3, Some(a));
        scene.sources[1].visible = false;
        let shown = |scene: &Scene| scene.sources.iter().filter(|s| s.visible).map(|s| s.id).collect::<Vec<_>>();
        assert!(scene.folder_shown(a, Canvas::Main));
        assert!(scene.show_folder(a, Canvas::Main, false));
        assert_eq!(shown(&scene), [4], "la de fuera no cambia");
        assert!(!scene.folder_shown(a, Canvas::Main));
        // Vuelven las que se veían: la 2 ya estaba oculta.
        assert!(scene.show_folder(a, Canvas::Main, true));
        assert_eq!(shown(&scene), [1, 3, 4]);
        assert!(scene.folder(a).unwrap().shown_before.is_empty());
        // Si ninguna de las recordadas sigue en la carpeta, vuelven todas.
        scene.show_folder(a, Canvas::Main, false);
        scene.set_folder(1, None);
        scene.set_folder(3, None);
        assert!(scene.show_folder(a, Canvas::Main, true));
        assert!(scene.sources.iter().find(|s| s.id == 2).unwrap().visible);
        // El lienzo vertical lleva su cuenta aparte.
        scene.show_folder(a, Canvas::Vertical, false);
        let two = scene.sources.iter().find(|s| s.id == 2).unwrap();
        assert!(two.visible && !two.layout(Canvas::Vertical).visible);
        assert!(scene.folder(a).unwrap().shown_before.is_empty());
        assert_eq!(scene.folder(a).unwrap().shown_before_vertical, [2]);
        // Una carpeta vacía o que no existe no tiene nada que mostrar.
        let empty = scene.add_folder("vacía", None);
        assert!(!scene.show_folder(empty, Canvas::Main, false) && !scene.show_folder(999, Canvas::Main, true));
        assert!(!scene.folder_shown(empty, Canvas::Main));
    }

    #[test]
    fn locking_dissolving_and_removing_a_folder() {
        let mut scene = scene(4);
        let a = scene.add_folder("a", Some(2));
        scene.set_folder(3, Some(a));
        assert!(!scene.folder_locked(a));
        assert!(scene.lock_folder(a, true) && !scene.lock_folder(a, true));
        assert!(scene.folder_locked(a));
        assert_eq!(scene.sources.iter().filter(|s| s.locked).map(|s| s.id).collect::<Vec<_>>(), [2, 3]);
        scene.sources[1].locked = false;
        assert!(!scene.folder_locked(a), "con una suelta ya no está bloqueada entera");
        // Deshacerla deja las fuentes en su sitio.
        assert!(scene.dissolve_folder(a) && !scene.dissolve_folder(a));
        assert_eq!(order(&scene), "1 2 3 4");
        assert!(scene.folders.is_empty());
        // Borrarla se lleva las suyas.
        let b = scene.add_folder("b", Some(1));
        scene.set_folder(4, Some(b));
        assert!(scene.remove_folder(b) && !scene.remove_folder(b));
        assert_eq!(order(&scene), "2 3");
    }

    #[test]
    fn broken_folders_are_repaired() {
        let mut scene = scene(6);
        let a = scene.add_folder("a", None);
        let b = scene.add_folder("b", None);
        // Desordenadas a mano (una configuración editada, una fuente pegada).
        for (id, folder) in [(2, a), (5, a), (3, b), (6, b)] {
            scene.sources.iter_mut().find(|s| s.id == id).unwrap().folder = Some(folder);
        }
        scene.sources[3].folder = Some(12345);
        scene.folders.push(Folder { id: a, ..Folder::new("repetida") });
        scene.normalize_folders();
        // Cada carpeta junta donde estaba su fuente de más atrás; la de la carpeta que no existe, suelta.
        assert_eq!(order(&scene), "1 2a 5a 3b 6b 4");
        assert_eq!(scene.folders.len(), 2);
        // Lo que ya está bien no cambia.
        let before = scene.clone();
        scene.normalize_folders();
        assert_eq!(scene, before);
        // Se guarda y se lee igual, y una escena de antes (sin carpetas) también.
        let saved = serde_json::to_string(&scene).unwrap();
        assert_eq!(serde_json::from_str::<Scene>(&saved).unwrap(), scene);
        let old = serde_json::to_string(&self::scene(2)).unwrap();
        assert!(!old.contains("folder"), "sin carpetas no se escribe nada nuevo: {old}");
    }
}
