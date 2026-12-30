//! Delaunay refinement of STAMP's triangular mesh. Geometry is immutable.
//! The transactional forwarding table publishes one entire cavity at a time.
use super::*;
use std::sync::OnceLock;

const MAX: usize = 6_291_456;
const QUEUE: usize = 524_288;
const NONE: u32 = u32::MAX;
const WIDTH: usize = 64;

// Keep the same transactions and cavity limits in the small test store.
macro_rules! yada_transactions {
    ($faces:tt, $queue:tt) => {
        stm::stm_module! {
            pub mod tx {
                pub shared {
                    retired:[u32;$faces],
                    queue:[u32;$queue],
                    top:u32,
                    cursor:u32,
                    scratch:[u32;896],
                }
                pub transaction take() -> u32 {
                    let n=read(top);
                    if n==0 { return 4294967295; }
                    write(top,n-1);
                    read(queue[n-1])
                }
                pub transaction push(x:u32) -> u32 {
                    let n=read(top);
                    write(queue[n],x);
                    write(top,n+1);
                    n
                }
                pub transaction replacement(x:u32) -> u32 { read(retired[x]) }
                pub transaction reserve(n:u32) -> u32 {
                    let base=read(cursor);
                    let limit=base+n;
                    check(limit<=$faces);
                    write(cursor,limit);
                    base
                }
                pub transaction stage(slot:u32,a:u32,b:u32,c:u32,d:u32,e:u32,f:u32,g:u32,h:u32) -> u32 {
                    write(scratch[slot],a);
                    write(scratch[slot+1],b);
                    write(scratch[slot+2],c);
                    write(scratch[slot+3],d);
                    write(scratch[slot+4],e);
                    write(scratch[slot+5],f);
                    write(scratch[slot+6],g);
                    write(scratch[slot+7],h);
                    0
                }
                pub transaction replace(slot:u32, total:u32, old:u32, batch:u32) -> bool {
                    local { checked: Vec<u32, 64> }
                    for i in 0..bounded(total,128) {
                        let id = read(scratch[slot+i]);
                        if read(retired[id])!=0 { return false; }
                        // Border IDs participate in validation only.
                        if i < old { checked.push(id); }
                    }
                    for i in 0..bounded(old,64) {
                        write(retired[checked.get(i)],batch);
                    }
                    true
                }
            }
        }
    };
}
yada_transactions!(6291456, 524288);
const _: () = assert!(tx::LOCAL_WORDS == WIDTH + 1);
const _: () = assert!(tx::READ_BOUND == 256 && tx::WRITE_BOUND == 64);
paper_app!(retired, queue, top, cursor, scratch);

#[derive(Clone, Copy, Debug, Default, PartialEq)]
struct Point {
    x: f64,
    y: f64,
}
impl Point {
    fn minus(self, other: Self) -> Self {
        Self {
            x: self.x - other.x,
            y: self.y - other.y,
        }
    }
    fn norm(self) -> f64 {
        self.x * self.x + self.y * self.y
    }
    fn cross(self, other: Self) -> f64 {
        self.x * other.y - self.y * other.x
    }
    fn dot(self, other: Self) -> f64 {
        self.x * other.x + self.y * other.y
    }
}

#[derive(Clone, Copy, Default)]
struct Face {
    pts: [Point; 3],
    near: [u32; 3],
    center: Point,
    r2: f64,
}

impl Face {
    fn new(pts: [Point; 3]) -> Self {
        let [a, b, c] = pts;
        let u = b.minus(a);
        let v = c.minus(a);
        let center = if c == a {
            Point {
                x: (a.x + b.x) * 0.5,
                y: (a.y + b.y) * 0.5,
            }
        } else {
            let d = 2. * u.cross(v);
            Point {
                x: a.x + (v.y * u.norm() - u.y * v.norm()) / d,
                y: a.y + (u.x * v.norm() - v.x * u.norm()) / d,
            }
        };
        Self {
            pts,
            near: [NONE; 3],
            center,
            r2: center.minus(a).norm(),
        }
    }
    fn segment(&self) -> bool {
        self.pts[0] == self.pts[2]
    }
    fn sides(&self) -> usize {
        if self.segment() { 1 } else { 3 }
    }
    fn edge(&self, i: usize) -> [Point; 2] {
        [self.pts[i], self.pts[(i + 1) % 3]]
    }
    fn side(&self, [a, b]: [Point; 2]) -> Option<usize> {
        (0..self.sides()).find(|&i| self.edge(i) == [a, b] || self.edge(i) == [b, a])
    }
    fn contains(&self, p: Point) -> bool {
        self.center.minus(p).norm() <= self.r2
    }
    fn area2(&self) -> f64 {
        self.pts[1]
            .minus(self.pts[0])
            .cross(self.pts[2].minus(self.pts[0]))
    }
    fn angles(&self) -> impl Iterator<Item = (usize, f64, f64)> + '_ {
        (0..3).map(|i| {
            let p = self.pts[(i + 2) % 3];
            let a = self.pts[i].minus(p);
            let b = self.pts[(i + 1) % 3].minus(p);
            (i, a.cross(b).abs(), a.dot(b))
        })
    }
}

struct Published {
    face: Face,
    parent: u32,
    batch: u32,
}

struct App {
    hash: String,
    mesh: Vec<Face>,
    bad: Vec<u32>,
    created: Vec<OnceLock<Published>>,
    area2: f64,
    nodes: usize,
}

#[derive(Default)]
struct Local {
    popped: usize,
    refined: usize,
    discarded: usize,
    retries: usize,
    splits: usize,
    removed: usize,
    added: usize,
    max_region: usize,
}

fn number<T: std::str::FromStr>(tokens: &mut std::str::SplitAsciiWhitespace<'_>) -> Result<T> {
    tokens
        .next()
        .and_then(|s| s.parse().ok())
        .context("malformed mesh")
}

fn load(smoke: bool) -> Result<App> {
    let n = if smoke { 10_000 } else { 1_000_000 };
    let mut hash = Sha256::new();
    let mut read = |ext: &str| -> Result<String> {
        let bytes =
            std::fs::read_to_string(format!("target/paper-stamp/yada/inputs/ttimeu{n}.2.{ext}"))?;
        hash.update(bytes.as_bytes());
        Ok(bytes)
    };
    let node = read("node")?;
    let mut values = node.split_ascii_whitespace();
    ensure!(number::<usize>(&mut values)? == n);
    ensure!(
        [
            number::<usize>(&mut values)?,
            number::<usize>(&mut values)?,
            number::<usize>(&mut values)?
        ] == [2usize, 0, 1]
    );
    let mut points = vec![Point::default(); n + 1];
    for (i, slot) in points.iter_mut().enumerate().skip(1) {
        ensure!(number::<usize>(&mut values)? == i);
        *slot = Point {
            x: number(&mut values)?,
            y: number(&mut values)?,
        };
        number::<usize>(&mut values)?;
    }
    let mut mesh = Vec::with_capacity(2 * n);
    let mut edges = Vec::with_capacity(6 * n);
    let mut area2 = 0.;
    for (extension, side_count) in [("ele", 3usize), ("poly", 1)] {
        let source = read(extension)?;
        let mut values = source.split_ascii_whitespace();
        if side_count == 1 {
            for expected in [0usize, 2, 0, 1] {
                ensure!(number::<usize>(&mut values)? == expected);
            }
        }
        let count: usize = number(&mut values)?;
        if side_count == 1 {
            ensure!(number::<usize>(&mut values)? == 1);
        } else {
            ensure!(number::<usize>(&mut values)? == 3 && number::<usize>(&mut values)? == 0);
        }
        ensure!(mesh.len() + count <= 2 * n);
        for i in 1..=count {
            ensure!(number::<usize>(&mut values)? == i);
            let a: usize = number(&mut values)?;
            let b: usize = number(&mut values)?;
            let third: usize = number(&mut values)?;
            let c = if side_count == 1 { a } else { third };
            ensure!([a, b, c].iter().all(|&v| v > 0 && v <= n));
            let ids = [a, b, c];
            let face = Face::new(ids.map(|v| points[v]));
            ensure!(face.r2.is_finite() && face.r2 > 0. && (side_count == 1 || face.area2() > 0.));
            area2 += face.area2();
            for j in 0..side_count {
                let (a, b) = (ids[j], ids[(j + 1) % 3]);
                let key = (a.min(b) << 20) | a.max(b);
                edges.push(((key as u64) << 24) | (3 * mesh.len() + j) as u64);
            }
            mesh.push(face);
        }
    }
    ensure!(mesh.len() == 2 * n - 2 && edges.len().is_multiple_of(2));
    edges.sort_unstable();
    for pair in edges.as_chunks::<2>().0 {
        ensure!(pair[0] >> 24 == pair[1] >> 24);
        let a = (pair[0] & 0xffffff) as usize;
        let b = (pair[1] & 0xffffff) as usize;
        mesh[a / 3].near[a % 3] = (b / 3) as u32;
        mesh[b / 3].near[b % 3] = (a / 3) as u32;
    }
    let capacity = if smoke { 100_000 } else { MAX - mesh.len() };
    let mut app = App {
        hash: hex(hash.finalize()),
        mesh,
        bad: Vec::new(),
        created: (0..capacity)
            .map(|_| std::hint::black_box(OnceLock::new()))
            .collect(),
        area2,
        nodes: n,
    };
    for (i, face) in app.mesh.iter().enumerate() {
        if app.is_bad(face) {
            app.bad.push(i as u32);
        }
    }
    ensure!(!app.bad.is_empty() && app.bad.len() <= QUEUE);
    let mut rng = Mt::new(0);
    let len = app.bad.len();
    for _ in 0..len {
        app.bad
            .swap(rng.next() as usize % len, rng.next() as usize % len);
    }
    Ok(app)
}

struct Cavity {
    ids: [u32; 128],
    old: usize,
    border: usize,
    fan: [Face; WIDTH],
    split: bool,
}

impl App {
    fn new(case: &Case) -> Result<Self> {
        load(case.smoke)
    }
    fn input_sha256(&self) -> String {
        self.hash.clone()
    }
    fn initial(&self) -> tx::Initial {
        let mut queue = [0; QUEUE];
        queue[..self.bad.len()].copy_from_slice(&self.bad);
        tx::Initial {
            retired: [0; MAX],
            queue,
            top: self.bad.len() as u32,
            cursor: self.mesh.len() as u32,
            scratch: [0; 896],
        }
    }
    fn local(&self, _id: usize) -> Local {
        Local::default()
    }

    fn face(&self, id: u32) -> &Face {
        let i = id as usize;
        if i < self.mesh.len() {
            &self.mesh[i]
        } else {
            &self.created[i - self.mesh.len()]
                .get()
                .expect("published face")
                .face
        }
    }
    fn is_bad(&self, face: &Face) -> bool {
        !face.segment()
            && face.angles().any(|(i, cross, dot)| {
                cross < dot * 0.267_949_192_431_122_7
                    || (dot < 0. && self.face(face.near[i]).segment())
            })
    }
    fn successor(&self, edge: [Point; 2], batch: u32) -> Option<u32> {
        let base = batch >> 8;
        (base..base + (batch & 255)).find(|&x| self.face(x).side(edge).is_some())
    }
    fn gather<B: Backend>(
        &self,
        root: u32,
        c: &mut Client<'_, '_, B>,
        m: &mut Meter,
    ) -> Step<Option<Cavity>> {
        let mut seed = root;
        'restart: loop {
            let mut cavity = Cavity {
                ids: [0; 128],
                old: 1,
                border: 0,
                fan: [Face::default(); WIDTH],
                split: self.face(seed).segment(),
            };
            cavity.ids[0] = seed;
            let point = self.face(seed).center;
            let mut next = 0;
            while next < cavity.old {
                let face = self.face(cavity.ids[next]);
                next += 1;
                for side in 0..face.sides() {
                    let edge = face.edge(side);
                    let mut v = face.near[side];
                    loop {
                        let batch = transact!(c, m, |db| tx::replacement::bind(db, v), |s| {
                            s.retired[v as usize]
                        })?;
                        if batch == 0 {
                            break;
                        }
                        let Some(replacement) = self.successor(edge, batch) else {
                            self.invalid_or_stale(&cavity.ids[..cavity.old], c, m)?;
                            return Ok(None);
                        };
                        v = replacement;
                    }
                    if cavity.ids[..cavity.old].contains(&v) {
                        continue;
                    }
                    let other = self.face(v);
                    let outside =
                        other.segment() && edge[1].minus(edge[0]).cross(point.minus(edge[0])) <= 0.;
                    if (other.contains(point) || outside) && (!cavity.split || !other.segment()) {
                        if other.segment() {
                            seed = v;
                            continue 'restart;
                        }
                        if cavity.old == WIDTH {
                            return Err(Fault::Capacity);
                        }
                        cavity.ids[cavity.old] = v;
                        cavity.old += 1;
                    } else {
                        if cavity.border == WIDTH {
                            return Err(Fault::Capacity);
                        }
                        let mut new = Face::new([edge[0], edge[1], point]);
                        new.near[0] = v;
                        cavity.fan[cavity.border] = new;
                        cavity.border += 1;
                    }
                }
            }
            for i in 0..cavity.border {
                cavity.ids[cavity.old + i] = cavity.fan[i].near[0];
            }
            if cavity.split {
                if cavity.border + 2 > WIDTH {
                    return Err(Fault::Capacity);
                }
                let [a, b] = self.face(seed).edge(0);
                cavity.fan[cavity.border] = Face::new([a, point, a]);
                cavity.fan[cavity.border + 1] = Face::new([point, b, point]);
            }
            return Ok(Some(cavity));
        }
    }

    // A traversal spans multiple transactions. A disappearing shared edge
    // can make the tentative polygon invalid before the final validation.
    fn invalid_or_stale<B: Backend>(
        &self,
        ids: &[u32],
        c: &mut Client<'_, '_, B>,
        m: &mut Meter,
    ) -> Step<bool> {
        for &v in ids {
            if transact!(c, m, |db| tx::replacement::bind(db, v), |s| {
                s.retired[v as usize]
            })? != 0
            {
                return Ok(false);
            }
        }
        Err(Fault::Invalid)
    }

    fn refine<B: Backend>(
        &self,
        id: usize,
        region: &mut Cavity,
        c: &mut Client<'_, '_, B>,
        m: &mut Meter,
    ) -> Step<bool> {
        let count = region.border + if region.split { 2 } else { 0 };
        let total = region.old + region.border;
        let ids = &region.ids[..total];
        if count != region.old + 2 {
            return self.invalid_or_stale(ids, c, m);
        }
        for i in 0..count {
            let mut face = region.fan[i];
            if !face.r2.is_finite() || (!face.segment() && face.area2() <= 0.) {
                return self.invalid_or_stale(ids, c, m);
            }
            for side in 0..face.sides() {
                if face.near[side] == NONE {
                    let edge = face.edge(side);
                    let Some(other) =
                        (0..count).find(|&k| k != i && region.fan[k].side(edge).is_some())
                    else {
                        return self.invalid_or_stale(ids, c, m);
                    };
                    face.near[side] = other as u32;
                }
            }
            region.fan[i] = face;
        }
        let base = transact!(c, m, |db| tx::reserve::bind(db, count as u32), |s| {
            let old = s.cursor;
            let limit = old
                .checked_add(count as u32)
                .filter(|&n| n <= MAX as u32)
                .ok_or(Fault::Capacity)?;
            s.cursor = limit;
            old
        })?;
        let batch = (base << 8) | count as u32;
        for (i, mut face) in region.fan[..count].iter().copied().enumerate() {
            // Only the original border side of a triangle already has a
            // global neighbour. Radial edges refer to this reserved batch.
            let start = usize::from(!face.segment());
            let end = face.sides();
            for neighbour in &mut face.near[start..end] {
                *neighbour += base;
            }
            let slot = self
                .created
                .get(base as usize + i - self.mesh.len())
                .ok_or(Fault::Capacity)?;
            slot.set(Published {
                face,
                parent: region.ids[0],
                batch,
            })
            .map_err(|_| Fault::Invalid)?;
        }
        let start = id * 128;
        for offset in (0..total).step_by(8) {
            let slot = start + offset;
            let [a, b, d, e, f, g, h, i] = region.ids[offset..offset + 8].try_into().unwrap();
            transact!(
                c,
                m,
                |db| tx::stage::bind(db, slot as u32, a, b, d, e, f, g, h, i),
                |s| {
                    s.scratch[slot..slot + 8].copy_from_slice(&[a, b, d, e, f, g, h, i]);
                    0u32
                }
            )?;
        }
        let changed = transact!(
            c,
            m,
            |db| tx::replace::bind(db, start as u32, total as u32, region.old as u32, batch),
            |s| {
                let valid = s.scratch[start..start + total]
                    .iter()
                    .all(|&x| s.retired[x as usize] == 0);
                if valid {
                    for &x in &s.scratch[start..start + region.old] {
                        s.retired[x as usize] = batch;
                    }
                }
                valid
            }
        )?;
        if changed {
            for x in base..base + count as u32 {
                if self.is_bad(self.face(x)) {
                    transact!(c, m, |db| tx::push::bind(db, x), |s| {
                        let top = s.top;
                        *s.queue.get_mut(top as usize).ok_or(Fault::Capacity)? = x;
                        s.top = top + 1;
                        top
                    })?;
                }
            }
        }
        Ok(changed)
    }

    fn work<B: Backend>(
        &self,
        id: usize,
        local: &mut Local,
        c: &mut Client<'_, '_, B>,
        m: &mut Meter,
    ) -> Step<()> {
        loop {
            let x = transact!(c, m, |db| tx::take::bind(db), |s| {
                if s.top == 0 {
                    NONE
                } else {
                    s.top -= 1;
                    s.queue[s.top as usize]
                }
            })?;
            if x == NONE {
                return Ok(());
            }
            local.popped += 1;
            loop {
                let old = transact!(c, m, |db| tx::replacement::bind(db, x), |s| {
                    s.retired[x as usize]
                })?;
                if old != 0 {
                    local.discarded += 1;
                    break;
                }
                if let Some(mut region) = self.gather(x, c, m)?
                    && self.refine(id, &mut region, c, m)?
                {
                    local.refined += 1;
                    local.splits += usize::from(region.split);
                    local.removed += region.old;
                    local.added += region.old + 2;
                    local.max_region = local.max_region.max(region.old);
                    if region.ids[..region.old].contains(&x) {
                        break;
                    }
                } else {
                    local.retries += 1;
                }
            }
        }
    }

    fn verify(&self, state: &tx::Initial, locals: &[Local]) -> Result<Value> {
        ensure!(state.top == 0);
        let mut live = 0;
        let mut segments = 0;
        let mut area2 = 0.;
        let mut min_angle = 180f64;
        let mut removed = 0;
        let mut unused = 0usize;
        for id in 0..state.cursor {
            if id as usize >= self.mesh.len() {
                let p = self.created[id as usize - self.mesh.len()]
                    .get()
                    .context("uninitialized face")?;
                if state.retired[p.parent as usize] != p.batch {
                    unused += 1;
                    continue;
                }
            }
            if state.retired[id as usize] != 0 {
                removed += 1;
                continue;
            }
            let face = self.face(id);
            live += 1;
            if face.segment() {
                segments += 1;
            } else {
                area2 += face.area2();
                ensure!(!self.is_bad(face), "unrefined element {id}");
                for (_, cross, dot) in face.angles() {
                    min_angle = min_angle.min(cross.atan2(dot).to_degrees());
                }
            }
            for i in 0..face.sides() {
                let edge = face.edge(i);
                let mut neighbour = face.near[i];
                while state.retired[neighbour as usize] != 0 {
                    neighbour = self
                        .successor(edge, state.retired[neighbour as usize])
                        .context("lost edge")?;
                }
                let other = self.face(neighbour);
                let side = other.side(edge).context("unmatched edge")?;
                if !face.segment() && !other.segment() {
                    let opposite = other.pts[(side + 2) % 3];
                    ensure!(
                        opposite.minus(face.center).norm() >= face.r2 * (1. - 1e-9),
                        "non-Delaunay edge"
                    );
                }
                let mut back = other.near[side];
                while state.retired[back as usize] != 0 {
                    back = self
                        .successor(edge, state.retired[back as usize])
                        .context("lost reverse edge")?;
                }
                ensure!(back == id, "asymmetric adjacency");
            }
        }
        let refined: usize = locals.iter().map(|l| l.refined).sum();
        let splits: usize = locals.iter().map(|l| l.splits).sum();
        ensure!(removed == locals.iter().map(|l| l.removed).sum::<usize>());
        ensure!(live == 2 * (self.nodes + refined) - 2 && min_angle >= 15. - 1e-9);
        ensure!((area2 / self.area2 - 1.).abs() < 1e-8);
        ensure!(segments == self.mesh.iter().filter(|f| f.segment()).count() + splits);
        ensure!(
            state.cursor as usize
                == self.mesh.len() + unused + locals.iter().map(|l| l.added).sum::<usize>()
        );
        Ok(
            json!({"units":locals.iter().map(|l|l.popped).sum::<usize>(),"success":refined,"iterations":refined,
            "restarts":locals.iter().map(|l|l.retries).sum::<usize>(),"obsolete":locals.iter().map(|l|l.discarded).sum::<usize>(),
            "initial_elements":self.mesh.len(),"initial_bad":self.bad.len(),"bad":0,"live":live,
            "min_angle":min_angle,"boundary_splits":splits,"reserved":state.cursor,"discarded_faces":unused,
            "max_cavity":locals.iter().map(|l|l.max_region).max()}),
        )
    }
}

#[test]
fn circumcircle_and_edges() {
    let a = Point { x: 0., y: 0. };
    let b = Point { x: 2., y: 0. };
    let c = Point { x: 0., y: 2. };
    let f = Face::new([a, b, c]);
    assert_eq!(f.center, Point { x: 1., y: 1. });
    assert_eq!(f.side([c, b]), Some(1));
    assert!(f.contains(a));
    assert!(!f.contains(Point { x: 3., y: 2. }));
    assert_eq!(Face::new([a, b, a]).center, Point { x: 1., y: 0. });
}

#[cfg(test)]
mod tests {
    use stm::containers::Failure;
    use stm_backends::Tl2;

    yada_transactions!(256, 8);

    #[test]
    fn replace_checks_the_last_border_and_reuses_only_validated_interior_ids() {
        let mut retired = [0; 256];
        retired[127] = 1;
        let mut scratch = [0; 896];
        let last = scratch.len() - 128;
        for i in 0..128 {
            scratch[i] = i as u32;
            scratch[last + i] = (255 - i) as u32;
        }
        let db = tx::Stm::<Tl2>::with_initial(tx::Initial {
            retired,
            scratch,
            queue: [0; 8],
            top: 0,
            cursor: 0,
        })
        .unwrap();
        let mut cx = tx::Context::<Tl2>::new();
        let policy = stm::Policy::max_attempts(1)
            .unwrap()
            .with_instruction_budget(tx::replace::K);
        let mut issue = |slot: usize, total, old| {
            tx::replace::bind(&db, slot as u32, total, old, 42)
                .unwrap()
                .run(&mut cx, policy)
                .result
        };
        assert_eq!(issue(0, 128, 64), Ok(false));
        let bounds = Err(Failure::Stm(stm::Fault::OutOfBounds));
        assert_eq!(issue(last, 129, 64), bounds);
        assert_eq!(issue(last, 128, 65), Err(Failure::Full));
        // A missing validated ID must abort even after a tentative write.
        assert_eq!(issue(last, 1, 2), bounds);
        assert_eq!(issue(last, 128, 64), Ok(true));
        assert_eq!(issue(last, 128, 64), Ok(false));
        retired[192..].fill(42);
        let values = db.into_values();
        assert_eq!(values.retired, retired);
        assert_eq!(values.scratch, scratch);
    }
}
