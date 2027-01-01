//! Almacén de resultados con memoria acotada.
//!
//! Las páginas menos usadas pasan a disco cuando un resultado, o todos juntos,
//! superan su presupuesto. Hay dos tipos de llamadas:
//!
//! - [`ResultSet::view`] es inmediata y la usa la interfaz. Nunca toca el disco ni
//!   espera a quien lo hace: el cerrojo que toma solo protege cambios en memoria.
//! - [`ResultSet::append`] y [`ResultSet::load`] pueden leer o escribir en disco.
//!   Deben llamarse desde el grupo de operaciones bloqueantes.

use std::{
    fmt,
    ops::Range,
    sync::{
        Arc, Mutex, MutexGuard, PoisonError, Weak,
        atomic::{AtomicU64, AtomicUsize, Ordering},
    },
};

use crate::{
    error::DbError,
    page::{Page, ValueRef},
    value::Column,
};

/// Crea un espacio en disco para cada resultado que lo necesite.
pub trait SpillFactory: Send + Sync {
    fn create(&self) -> Result<Box<dyn Spill>, StoreError>;
}

/// Páginas de un resultado guardadas en disco. Al descartarlo se borran.
pub trait Spill: Send + Sync {
    fn write(&self, page: &Page) -> Result<SpillRef, StoreError>;
    fn read(&self, at: SpillRef) -> Result<Page, StoreError>;
}

/// Posición de una página dentro de su [`Spill`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct SpillRef {
    pub offset: u64,
    pub len: u64,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum StoreError {
    /// Se alcanzó el límite de disco para resultados.
    DiskLimit,
    Io(String),
}

impl fmt::Display for StoreError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::DiskLimit => f.write_str("Se alcanzó el límite de disco para resultados."),
            Self::Io(message) => write!(f, "No se pudo usar el disco: {message}"),
        }
    }
}

impl std::error::Error for StoreError {}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Limits {
    /// Memoria por resultado.
    pub per_result: usize,
    /// Memoria de todos los resultados juntos.
    pub total: usize,
}

impl Default for Limits {
    fn default() -> Self {
        Self {
            per_result: 64 * 1024 * 1024,
            total: 256 * 1024 * 1024,
        }
    }
}

/// Dueño de los presupuestos. Hay uno por aplicación.
pub struct ResultStore {
    shared: Arc<Shared>,
}

struct Shared {
    limits: Limits,
    spills: Box<dyn SpillFactory>,
    sets: Mutex<Vec<Weak<ResultSet>>>,
    memory: AtomicUsize,
    clock: AtomicU64,
    /// Serializa el paso de páginas a disco. `view` nunca lo toma.
    evicting: Mutex<()>,
}

impl ResultStore {
    pub fn new(limits: Limits, spills: Box<dyn SpillFactory>) -> Self {
        Self {
            shared: Arc::new(Shared {
                limits,
                spills,
                sets: Mutex::default(),
                memory: AtomicUsize::new(0),
                clock: AtomicU64::new(0),
                evicting: Mutex::default(),
            }),
        }
    }

    /// Crea un resultado vacío. Su memoria y su disco se liberan al descartarlo.
    pub fn create(&self, columns: Arc<[Column]>) -> Arc<ResultSet> {
        let set = Arc::new(ResultSet {
            shared: self.shared.clone(),
            columns,
            inner: Mutex::new(Inner {
                slots: Vec::new(),
                rows: 0,
                memory: 0,
                status: Status::Receiving,
            }),
            spill: Mutex::default(),
        });
        let mut sets = lock(&self.shared.sets);
        sets.retain(|set| set.strong_count() > 0);
        sets.push(Arc::downgrade(&set));
        set
    }

    /// Memoria que ocupan ahora las páginas de todos los resultados.
    pub fn memory(&self) -> usize {
        self.shared.memory.load(Ordering::Relaxed)
    }
}

/// Filas de un conjunto de resultados.
pub struct ResultSet {
    shared: Arc<Shared>,
    columns: Arc<[Column]>,
    inner: Mutex<Inner>,
    /// Solo lo usan las llamadas que tocan el disco.
    spill: Mutex<Option<Arc<dyn Spill>>>,
}

struct Inner {
    slots: Vec<Slot>,
    rows: u64,
    memory: usize,
    status: Status,
}

/// Una página, en memoria, en disco o en ambos. Como es inmutable, la copia en
/// disco sigue valiendo si la página vuelve a memoria.
struct Slot {
    first_row: u64,
    bytes: usize,
    page: Option<Arc<Page>>,
    spilled: Option<SpillRef>,
    last_used: u64,
}

#[derive(Debug, Clone, PartialEq)]
pub enum Status {
    Receiving,
    /// Hay más filas, pero nadie las ha pedido todavía.
    Paused,
    Complete,
    /// No llegarán más filas aunque existan.
    Partial(String),
    Failed(DbError),
}

/// Identifica una página que hay que cargar con [`ResultSet::load`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct PageId(usize);

/// Instantánea de un intervalo de filas.
#[derive(Debug, Clone)]
pub struct Window {
    rows: Range<u64>,
    pages: Vec<Arc<Page>>,
    /// Páginas del intervalo que están en disco.
    pub missing: Vec<PageId>,
    /// Filas recibidas hasta ahora.
    pub total_rows: u64,
    pub status: Status,
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub enum Cell<'a> {
    Loaded(ValueRef<'a>),
    /// La fila existe, pero su página está en disco.
    Pending,
}

impl Window {
    /// Intervalo cubierto: el pedido, recortado a las filas que existen.
    pub fn rows(&self) -> Range<u64> {
        self.rows.clone()
    }

    /// Celda en la fila absoluta `row`, o `None` si queda fuera de la ventana.
    pub fn get(&self, row: u64, column: usize) -> Option<Cell<'_>> {
        if !self.rows.contains(&row) {
            return None;
        }
        let after = self.pages.partition_point(|page| page.first_row() <= row);
        let page = after.checked_sub(1).map(|index| &self.pages[index]);
        match page.filter(|page| row < page.first_row() + page.rows() as u64) {
            Some(page) => page
                .get((row - page.first_row()) as usize, column)
                .map(Cell::Loaded),
            None => Some(Cell::Pending),
        }
    }
}

impl ResultSet {
    pub fn columns(&self) -> &Arc<[Column]> {
        &self.columns
    }

    /// Memoria que ocupan ahora las páginas de este resultado.
    pub fn memory(&self) -> usize {
        lock(&self.inner).memory
    }

    pub fn set_status(&self, status: Status) {
        lock(&self.inner).status = status;
    }

    /// Estado actual del intervalo `rows`. Inmediata: apta para el hilo de interfaz.
    pub fn view(&self, rows: Range<u64>) -> Window {
        let now = self.shared.tick();
        let mut inner = lock(&self.inner);
        let end = rows.end.min(inner.rows);
        let rows = rows.start.min(end)..end;
        let mut window = Window {
            rows: rows.clone(),
            pages: Vec::new(),
            missing: Vec::new(),
            total_rows: inner.rows,
            status: inner.status.clone(),
        };
        if rows.is_empty() {
            return window;
        }
        let first = inner.slots.partition_point(|s| s.first_row <= rows.start) - 1;
        for (index, slot) in inner.slots.iter_mut().enumerate().skip(first) {
            if slot.first_row >= rows.end {
                break;
            }
            slot.last_used = now;
            match &slot.page {
                Some(page) => window.pages.push(page.clone()),
                None => window.missing.push(PageId(index)),
            }
        }
        window
    }

    /// Añade la página siguiente y, si hace falta, pasa otras a disco.
    ///
    /// La página se conserva siempre. Un error indica que no se pudo bajar del
    /// presupuesto: quien llama debe dejar de pedir filas.
    ///
    /// # Panics
    ///
    /// Si la página está vacía o no continúa donde acabó la anterior: es un error
    /// del conector.
    pub fn append(&self, page: Page) -> Result<(), StoreError> {
        let bytes = page.byte_size();
        {
            let now = self.shared.tick();
            let mut inner = lock(&self.inner);
            assert_eq!(page.first_row(), inner.rows, "páginas no contiguas");
            assert!(page.rows() > 0, "página vacía");
            inner.rows += page.rows() as u64;
            inner.memory += bytes;
            inner.slots.push(Slot {
                first_row: page.first_row(),
                bytes,
                page: Some(Arc::new(page)),
                spilled: None,
                last_used: now,
            });
            self.shared.memory.fetch_add(bytes, Ordering::Relaxed);
        }
        self.shared.enforce(self)
    }

    /// Trae de disco una página que [`view`](Self::view) declaró ausente.
    pub fn load(&self, id: PageId) -> Result<(), StoreError> {
        let at = {
            let inner = lock(&self.inner);
            match inner.slots.get(id.0) {
                Some(slot) if slot.page.is_none() => slot.spilled,
                _ => return Ok(()),
            }
        };
        let at = at.expect("una página fuera de memoria está en disco");
        let page = Arc::new(self.spill()?.read(at)?);
        {
            let now = self.shared.tick();
            let mut inner = lock(&self.inner);
            let slot = &mut inner.slots[id.0];
            slot.last_used = now;
            if slot.page.is_none() {
                slot.page = Some(page);
                let bytes = slot.bytes;
                inner.memory += bytes;
                self.shared.memory.fetch_add(bytes, Ordering::Relaxed);
            }
        }
        self.shared.enforce(self)
    }

    fn spill(&self) -> Result<Arc<dyn Spill>, StoreError> {
        let mut spill = lock(&self.spill);
        if let Some(spill) = &*spill {
            return Ok(spill.clone());
        }
        let created: Arc<dyn Spill> = self.shared.spills.create()?.into();
        *spill = Some(created.clone());
        Ok(created)
    }

    /// Uso de su página más antigua en memoria. La última usada nunca se
    /// ofrece: es la que alguien acaba de pedir.
    fn oldest(&self) -> Option<(u64, usize)> {
        let inner = lock(&self.inner);
        let resident = || {
            let slots = inner.slots.iter().enumerate();
            slots.filter(|(_, slot)| slot.page.is_some())
        };
        let newest = resident().map(|(_, slot)| slot.last_used).max()?;
        resident()
            .filter(|(_, slot)| slot.last_used < newest)
            .map(|(index, slot)| (slot.last_used, index))
            .min()
    }

    /// Saca una página de memoria, escribiéndola antes si no estaba en disco.
    fn evict(&self, index: usize) -> Result<(), StoreError> {
        let to_write = {
            let inner = lock(&self.inner);
            let slot = &inner.slots[index];
            slot.page.clone().filter(|_| slot.spilled.is_none())
        };
        let written = match to_write {
            Some(page) => Some(self.spill()?.write(&page)?),
            None => None,
        };
        let mut inner = lock(&self.inner);
        let slot = &mut inner.slots[index];
        slot.spilled = slot.spilled.or(written);
        if slot.page.take().is_some() {
            let bytes = slot.bytes;
            inner.memory -= bytes;
            self.shared.memory.fetch_sub(bytes, Ordering::Relaxed);
        }
        Ok(())
    }
}

impl Drop for ResultSet {
    fn drop(&mut self) {
        let memory = lock(&self.inner).memory;
        self.shared.memory.fetch_sub(memory, Ordering::Relaxed);
    }
}

impl Shared {
    fn tick(&self) -> u64 {
        self.clock.fetch_add(1, Ordering::Relaxed)
    }

    /// Vuelve a los presupuestos pasando a disco las páginas usadas hace más tiempo.
    fn enforce(&self, current: &ResultSet) -> Result<(), StoreError> {
        let over_result = || current.memory() > self.limits.per_result;
        let over_total = || self.memory.load(Ordering::Relaxed) > self.limits.total;
        if !over_result() && !over_total() {
            return Ok(());
        }
        let _guard = lock(&self.evicting);
        while over_result() {
            let Some((_, index)) = current.oldest() else {
                break;
            };
            current.evict(index)?;
        }
        while over_total() {
            let sets: Vec<_> = lock(&self.sets).iter().filter_map(Weak::upgrade).collect();
            let oldest = sets
                .iter()
                .filter_map(|set| set.oldest().map(|(used, index)| (used, index, set)))
                .min_by_key(|(used, ..)| *used);
            let Some((_, index, set)) = oldest else { break };
            set.evict(index)?;
        }
        Ok(())
    }
}

/// Un `panic` ajeno no deja datos a medias: cada sección solo cambia memoria.
fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{page::PageBuilder, value::Value};

    /// Disco en memoria, con un máximo de páginas.
    struct FakeDisk {
        max_pages: usize,
    }

    struct FakeSpill {
        max_pages: usize,
        pages: Mutex<Vec<Page>>,
    }

    impl SpillFactory for FakeDisk {
        fn create(&self) -> Result<Box<dyn Spill>, StoreError> {
            Ok(Box::new(FakeSpill {
                max_pages: self.max_pages,
                pages: Mutex::default(),
            }))
        }
    }

    impl Spill for FakeSpill {
        fn write(&self, page: &Page) -> Result<SpillRef, StoreError> {
            let mut pages = lock(&self.pages);
            if pages.len() == self.max_pages {
                return Err(StoreError::DiskLimit);
            }
            pages.push(page.clone());
            Ok(SpillRef {
                offset: pages.len() as u64 - 1,
                len: 1,
            })
        }

        fn read(&self, at: SpillRef) -> Result<Page, StoreError> {
            Ok(lock(&self.pages)[at.offset as usize].clone())
        }
    }

    const ROWS: u64 = 10;

    fn page(index: u64) -> Page {
        let first = index * ROWS;
        let mut builder = PageBuilder::new(first, 1);
        for row in first..first + ROWS {
            builder.push_row([Value::Int(row as i64)]);
        }
        builder.finish()
    }

    fn store(per_result: usize, total: usize, max_pages: usize) -> ResultStore {
        let size = page(0).byte_size();
        let limits = Limits {
            per_result: per_result * size,
            total: total * size,
        };
        ResultStore::new(limits, Box::new(FakeDisk { max_pages }))
    }

    fn fill(store: &ResultStore, pages: u64) -> Arc<ResultSet> {
        let set = store.create([].into());
        for index in 0..pages {
            set.append(page(index)).unwrap();
        }
        set
    }

    fn int(window: &Window, row: u64) -> Option<Cell<'_>> {
        window.get(row, 0)
    }

    #[test]
    fn windows_cross_pages_and_stop_at_the_end() {
        let store = store(10, 10, 100);
        let set = fill(&store, 3);
        let window = set.view(8..12);
        assert_eq!(int(&window, 9), Some(Cell::Loaded(ValueRef::Int(9))));
        assert_eq!(int(&window, 10), Some(Cell::Loaded(ValueRef::Int(10))));
        assert_eq!(int(&window, 12), None);
        assert_eq!(set.view(25..99).rows(), 25..30);
        assert!(set.view(50..60).rows().is_empty());
        assert!(store.create([].into()).view(0..10).rows().is_empty());
    }

    #[test]
    fn old_pages_move_to_disk_and_come_back_intact() {
        let store = store(2, 10, 100);
        let set = fill(&store, 5);
        assert_eq!(set.memory(), 2 * page(0).byte_size());
        assert_eq!(store.memory(), set.memory());

        let window = set.view(0..ROWS);
        assert_eq!(int(&window, 3), Some(Cell::Pending));
        assert_eq!(window.missing.len(), 1);
        set.load(window.missing[0]).unwrap();
        let window = set.view(0..ROWS);
        assert!(window.missing.is_empty());
        assert_eq!(int(&window, 3), Some(Cell::Loaded(ValueRef::Int(3))));
        assert!(set.memory() <= 2 * page(0).byte_size());
    }

    #[test]
    fn viewed_pages_stay_in_memory_longer() {
        let store = store(2, 10, 100);
        let set = fill(&store, 2);
        set.view(0..1);
        set.append(page(2)).unwrap();
        assert!(set.view(0..1).missing.is_empty(), "salió la página en uso");
        assert_eq!(set.view(ROWS..ROWS + 1).missing.len(), 1);
    }

    #[test]
    fn the_total_budget_evicts_from_the_oldest_result() {
        let store = store(10, 4, 100);
        let old = fill(&store, 3);
        let new = fill(&store, 3);
        assert!(store.memory() <= 4 * page(0).byte_size());
        assert_eq!(old.memory(), page(0).byte_size());
        assert_eq!(new.memory(), 3 * page(0).byte_size());
    }

    #[test]
    fn a_page_returning_from_disk_is_not_written_twice() {
        let store = store(1, 10, 3);
        let set = fill(&store, 3);
        for _ in 0..10 {
            for index in 0..3 {
                set.load(PageId(index)).unwrap();
            }
        }
    }

    #[test]
    fn a_full_disk_keeps_every_row() {
        let store = store(1, 10, 1);
        let set = fill(&store, 2);
        assert_eq!(set.append(page(2)), Err(StoreError::DiskLimit));
        let window = set.view(0..3 * ROWS);
        assert_eq!((window.total_rows, window.missing.len()), (30, 1));
        assert_eq!(int(&window, 25), Some(Cell::Loaded(ValueRef::Int(25))));
    }

    #[test]
    fn dropping_a_result_returns_its_memory() {
        let store = store(10, 10, 100);
        drop(fill(&store, 3));
        assert_eq!(store.memory(), 0);
    }

    #[test]
    fn viewing_never_waits_for_a_slow_disk() {
        use std::{sync::mpsc, thread, time::Duration};

        struct StuckDisk(Mutex<Option<mpsc::Receiver<()>>>, mpsc::Sender<()>);
        struct StuckSpill(Mutex<mpsc::Receiver<()>>, mpsc::Sender<()>);
        impl SpillFactory for StuckDisk {
            fn create(&self) -> Result<Box<dyn Spill>, StoreError> {
                let release = lock(&self.0).take().expect("un solo resultado");
                Ok(Box::new(StuckSpill(Mutex::new(release), self.1.clone())))
            }
        }
        impl Spill for StuckSpill {
            fn write(&self, _: &Page) -> Result<SpillRef, StoreError> {
                self.1.send(()).unwrap();
                lock(&self.0).recv().unwrap();
                Ok(SpillRef { offset: 0, len: 0 })
            }
            fn read(&self, _: SpillRef) -> Result<Page, StoreError> {
                unreachable!()
            }
        }

        let (release, released) = mpsc::channel();
        let (started, writing) = mpsc::channel();
        let limits = Limits {
            per_result: 1,
            total: usize::MAX,
        };
        let disk = StuckDisk(Mutex::new(Some(released)), started);
        let store = ResultStore::new(limits, Box::new(disk));
        let set = store.create([].into());
        set.append(page(0)).unwrap();
        thread::scope(|scope| {
            scope.spawn(|| set.append(page(1)).unwrap());
            writing.recv().unwrap();
            let (viewed, done) = mpsc::channel();
            let set = &set;
            scope.spawn(move || viewed.send(set.view(0..20).total_rows).unwrap());
            let result = done.recv_timeout(Duration::from_secs(5));
            release.send(()).unwrap();
            assert_eq!(result, Ok(20), "la lectura esperó al disco");
        });
    }
}
