//! Finds vectors for a block from those of blocks around it, before it and in other pictures.

use super::block::{Motion, NO_MOTION, Unit};
use super::motion::round;
use crate::avs2::motion::{NOTHING, Vector};

/// How many vectors of earlier blocks are remembered.
const MOST_RECENT: usize = 23;

/// What blocks used before, the last one at the end.
#[derive(Debug, Clone, Default)]
pub struct Recent(Vec<Motion>);

impl Recent {
    pub fn push(&mut self, motion: Motion) {
        if self.0.len() == MOST_RECENT {
            self.0.remove(0);
        }
        self.0.push(motion);
    }

    pub fn clear(&mut self) {
        self.0.clear();
    }

    /// Counts from the end, starting with 1.
    fn get(&self, number: usize) -> Option<&Motion> {
        self.0.get(self.0.len().checked_sub(number)?)
    }
}

/// The picture whose vectors can be used.
#[derive(Clone, Copy)]
pub struct Other<'a> {
    pub motions: &'a [Motion],
    pub time: i32,
    /// The times of the pictures in its first list. They are used for the second one too.
    pub times: &'a [i32],
    /// The list that is used for both, if the stream says so.
    pub list: Option<usize>,
}

/// What is the same for all blocks of a picture.
#[derive(Clone, Copy)]
pub struct Rules<'a> {
    pub has_both: bool,
    pub time: i32,
    /// The times of the pictures in both lists.
    pub times: [&'a [i32]; 2],
    pub other: Other<'a>,
    /// The largest block, as a power of two.
    pub tree_log: u32,
    pub has_recent: bool,
}

/// A block and the units around it. All numbers count units of 4x4 samples.
#[derive(Clone, Copy)]
pub struct Around<'a> {
    pub units: &'a [Unit],
    pub columns: usize,
    pub rows: usize,
    pub x: usize,
    pub y: usize,
    pub width: usize,
    pub height: usize,
}

/// The vectors at the corners of a block that can turn and grow: at the top left, at the top right
/// and at the bottom left.
pub type Corners = [Vector; 3];

/// Such vectors for both lists.
#[derive(Debug, Clone, Copy)]
pub struct Model {
    pub corners: [Corners; 2],
    pub sources: [i8; 2],
    /// Whether the third corner is used.
    pub has_third: bool,
}

const ZERO: Vector = Vector { x: 0, y: 0 };

/// How many bits factors for vectors have after the point.
const SHIFT: u32 = 5;

fn limit(value: i32) -> i16 {
    value.clamp(-0x8000, 0x7FFF) as i16
}

/// Changes a vector for another distance.
fn scale(vector: Vector, ratio: i32) -> Vector {
    vector.map(|value| {
        let value = i32::from(value).wrapping_mul(ratio);
        let size = value.wrapping_abs().wrapping_add(1 << (SHIFT - 1)) >> SHIFT;
        limit(if value < 0 { -size } else { size })
    })
}

fn ratio(distance: i32, whole: i32) -> i32 {
    (distance << SHIFT).checked_div(whole).unwrap_or(0)
}

/// Candidates without repetitions.
struct List {
    motions: [Motion; 6],
    count: usize,
    most: usize,
    has_both: bool,
    /// Whether blocks of this size can use both lists.
    can_mix: bool,
}

impl List {
    /// Returns whether it was new.
    fn add(&mut self, mut motion: Motion) -> bool {
        if !self.has_both || (!self.can_mix && motion.sources[0] != NOTHING) {
            motion.sources[1] = NOTHING;
            motion.vectors[1] = ZERO;
        }
        let is_new = !self.motions[..self.count].contains(&motion);
        if is_new {
            self.motions[self.count] = motion;
            self.count += 1;
        }
        is_new
    }

    fn is_full(&self) -> bool {
        self.count >= self.most
    }
}

impl<'a> Around<'a> {
    /// Gets a unit at a place relative to the block, if it is decoded and in the same tile.
    pub fn get(&self, x: isize, y: isize) -> Option<&'a Unit> {
        let x = self.x.checked_add_signed(x).filter(|x| *x < self.columns)?;
        let y = self.y.checked_add_signed(y).filter(|y| *y < self.rows)?;
        let tile = self.units[self.y * self.columns + self.x].tile;
        let unit = &self.units[y * self.columns + x];
        (unit.is_done && unit.tile == tile).then_some(unit)
    }

    /// The same for units that are predicted from other pictures.
    fn inter(&self, x: isize, y: isize) -> Option<&'a Unit> {
        let unit = self.get(x, y)?;
        (!unit.is_intra && !unit.is_copy).then_some(unit)
    }

    /// Whether the blocks on the left and on the right are decoded.
    pub fn sides(&self) -> [bool; 2] {
        [-1, self.width as isize].map(|x| self.get(x, 0).is_some())
    }

    fn size(&self) -> (isize, isize) {
        (self.width as isize, self.height as isize)
    }

    fn is_small(&self) -> bool {
        self.width * self.height <= 2
    }

    /// The five units whose vectors are used.
    fn neighbors(&self) -> [Option<&'a Unit>; 5] {
        let (width, height) = self.size();
        let places = match self.sides() {
            [true, true] => [
                (-1, height - 1),
                (width, height - 1),
                (0, -1),
                (width, -1),
                (-1, -1),
            ],
            [false, true] => [
                (width, height - 1),
                (0, -1),
                (-1, -1),
                (width, height),
                (width, -1),
            ],
            _ => [
                (-1, height - 1),
                (width - 1, -1),
                (width, -1),
                (-1, height),
                (-1, -1),
            ],
        };
        places.map(|(x, y)| self.inter(x, y))
    }

    /// The vectors of another picture at a place, for the first pictures of the lists.
    fn find_other(&self, rules: &Rules, (x, y): (usize, usize)) -> Motion {
        let other = &rules.other;
        let found = &other.motions[(y & !1) * self.columns + (x & !1)];
        let mut motion = NO_MOTION;
        for list in 0..2 {
            let from = other.list.unwrap_or(list);
            let Ok(source) = usize::try_from(found.sources[from]) else {
                continue;
            };
            let whole = other.time - other.times.get(source).copied().unwrap_or(other.time);
            if whole == 0 {
                continue;
            }
            let distance = rules.time - rules.times[list].first().copied().unwrap_or(rules.time);
            motion.sources[list] = 0;
            motion.vectors[list] = scale(found.vectors[from], ratio(distance, whole));
        }
        // These limits do not care that vectors count quarters of samples, and the sign of the
        // lower one is wrong.
        let cut = |value: i16, start: usize, count: usize| {
            let most = 4 * count as i32 + 143;
            let place = 4 * start as i32;
            let value = match i32::from(value) + place < -144 {
                true => (144 - place) as i16,
                false => value,
            };
            match i32::from(value) + place > most {
                true => (most - place) as i16,
                false => value,
            }
        };
        motion.vectors = motion.vectors.map(|vector| Vector {
            x: cut(vector.x, self.x, self.columns),
            y: cut(vector.y, self.y, self.rows),
        });
        motion
    }

    fn is_same_row(&self, rules: &Rules, y: usize) -> bool {
        let log = rules.tree_log - 2;
        y < self.rows && y >> log == (y - 1) >> log
    }

    /// Motion that can be used as it is. `is_refined` is whether the vectors around are taken as
    /// they were after a search.
    pub fn merge(&self, rules: &Rules, recent: &Recent, is_refined: bool) -> [Motion; 6] {
        let is_small = self.is_small();
        let mut list = List {
            motions: [NO_MOTION; 6],
            count: 0,
            most: if is_small { 4 } else { 6 },
            has_both: rules.has_both,
            can_mix: self.width + self.height > 3,
        };
        for unit in self.neighbors() {
            if let Some(unit) = unit {
                let mut motion = unit.motion;
                if is_refined {
                    motion.vectors = unit.refined;
                }
                list.add(motion);
            }
            if list.count == list.most - 1 {
                break;
            }
        }
        // The middle, and if that is not new the bottom and the side.
        let Around {
            x,
            y,
            width,
            height,
            ..
        } = *self;
        let (bottom, log) = (y + height, rules.tree_log - 2);
        let has_bottom = self.is_same_row(rules, bottom);
        let (below, side) = match self.sides() {
            [false, true] => {
                let has_side = x > 0 && x >> log == (x - 1) >> log;
                (x, has_side.then(|| (x - 1, bottom - 1)))
            }
            _ => {
                let right = x + width;
                let has_side = right < self.columns && right >> log == (right - 1) >> log;
                (right - 1, has_side.then_some((right, bottom - 1)))
            }
        };
        let places = [
            Some((x + width / 2, y + height / 2)),
            has_bottom.then_some((below, bottom)),
            side,
        ];
        for place in places.into_iter().flatten() {
            let motion = self.find_other(rules, place);
            if motion.sources != [NOTHING; 2] && list.add(motion) {
                break;
            }
        }
        let farthest = if is_small { 15 } else { 23 };
        for number in (3..=farthest).step_by(4) {
            let Some(motion) = recent.get(number).filter(|_| !list.is_full()) else {
                break;
            };
            list.add(*motion);
        }
        if rules.has_both && list.can_mix {
            let count = list.count;
            let pairs = (1..count).flat_map(|b| (0..b).flat_map(move |a| [(a, b), (b, a)]));
            for (first, second) in pairs {
                if list.is_full() {
                    break;
                }
                let (first, second) = (list.motions[first], list.motions[second]);
                if first.sources[0] != NOTHING && second.sources[1] != NOTHING {
                    list.motions[list.count] = Motion {
                        vectors: [first.vectors[0], second.vectors[1]],
                        sources: [first.sources[0], second.sources[1]],
                    };
                    list.count += 1;
                }
            }
        }
        let has_second = rules.has_both && list.can_mix;
        list.motions[list.count..].fill(Motion {
            vectors: [ZERO; 2],
            sources: [0, if has_second { 0 } else { NOTHING }],
        });
        list.motions
    }

    /// Changes one of the first four candidates by a step. The number has two bits for the lists,
    /// two for the candidate, three for the length and two for the direction.
    pub fn with_step(&self, rules: &Rules, recent: &Recent, number: usize) -> Motion {
        let base = self.merge(rules, recent, true)[number >> 5 & 3];
        let group = number >> 7;
        let now = rules.time;
        let wide = |vector: Vector| [i32::from(vector.x), i32::from(vector.y)];
        let mut vectors = base.vectors.map(wide);
        let mut sources = base.sources;
        if !rules.has_both {
            let count = rules.times[0].len();
            let source = sources[0];
            sources[0] = match (group, count) {
                (0, _) | (_, 1) | (2, 2) => source,
                (1, _) => i8::from(source == 0),
                _ if source < 2 => 2,
                _ => 1,
            };
            let far = |source: i8| {
                let time = rules.times[0].get(source.max(0) as usize);
                now - time.copied().unwrap_or(now)
            };
            if group > 0 && (count == 1 || (group == 2 && count == 2)) {
                vectors[0][0] += if group == 1 { 3 } else { -3 };
            } else if group > 0 {
                // The sign is lost here.
                let ratio = ratio(far(source), far(sources[0]));
                vectors[0] = vectors[0].map(|value| {
                    let value = value.wrapping_mul(ratio).wrapping_abs();
                    i32::from(limit(value.wrapping_add(16) >> SHIFT))
                });
            }
        } else {
            let mut whole = vectors;
            let mut both = sources;
            if let Some(list) = (0..2).find(|list| sources[1 - *list] == NOTHING) {
                // The vector for the other list goes on in the same way.
                let far = now - rules.times[list][sources[list].max(0) as usize];
                let times = rules.times[1 - list];
                let is_second = times.len() > 1 && times[1] - now == far;
                both[1 - list] = i8::from(is_second);
                let ratio = ratio(now - times[usize::from(is_second)], far);
                whole[1 - list] = wide(scale(base.vectors[list], ratio));
            }
            let used = match (sources[0] != NOTHING, sources[1] != NOTHING, group) {
                _ if group == 0 && self.is_small() => [true, false],
                (true, true, 0) | (true, false, 1) | (false, true, 1) => [true; 2],
                (true, true, 1) | (true, false, 0) | (false, true, 2) => [true, false],
                _ => [false, true],
            };
            for list in 0..2 {
                sources[list] = NOTHING;
                if used[list] {
                    sources[list] = both[list];
                    vectors[list] = whole[list];
                }
            }
        }
        let length = 1 << (number >> 2 & 7);
        let mut lengths = [length; 2];
        if let [Ok(first), Ok(second)] = sources.map(usize::try_from) {
            let times = [rules.times[0][first] - now, rules.times[1][second] - now];
            let far = times.map(i32::abs);
            // The nearer picture gets a shorter step.
            let near = usize::from(far[1] < far[0]);
            let ratio = ratio(far[near], far[1 - near]);
            lengths[near] = i32::from(limit((ratio * length + 16) >> SHIFT));
            if (times[0] < 0) != (times[1] < 0) {
                lengths[1] = -lengths[1];
            }
        }
        for (vector, length) in vectors.iter_mut().zip(lengths) {
            let length = if number & 1 == 1 { -length } else { length };
            vector[number >> 1 & 1] += length;
        }
        if !rules.has_both {
            vectors[1] = [0; 2];
        }
        Motion {
            vectors: vectors.map(|[x, y]| Vector {
                x: x as i16,
                y: y as i16,
            }),
            sources,
        }
    }

    /// The first vector around for a list, best one for the picture that is wanted.
    fn nearest(
        &self,
        rules: &Rules,
        recent: &Recent,
        neighbors: &[Option<&Unit>; 5],
        list: usize,
        wanted: i8,
    ) -> (i8, Vector) {
        let around = || neighbors[..2].iter().flatten().map(|unit| unit.motion);
        let before = || {
            let most = if rules.has_recent { 4 } else { 0 };
            (1..=most).map_while(|number| recent.get(number).copied())
        };
        let get = |motion: Motion| (motion.sources[list], motion.vectors[list]);
        let found = around().map(get).find(|(source, _)| *source == wanted);
        let found = found.or_else(|| around().map(get).find(|(source, _)| *source != NOTHING));
        let found = found.or_else(|| before().map(get).find(|(source, _)| *source == wanted));
        let found = found.or_else(|| before().map(get).find(|(source, _)| *source != NOTHING));
        found.unwrap_or((0, ZERO))
    }

    /// The picture for a block that does not say it. `place` is also how exact its vectors are.
    pub fn source(&self, rules: &Rules, recent: &Recent, list: usize, place: usize) -> i8 {
        let neighbors = self.neighbors();
        let source = neighbors[place].map_or(NOTHING, |unit| unit.motion.sources[list]);
        match source {
            NOTHING => self.nearest(rules, recent, &neighbors, list, 0).0,
            source => source,
        }
    }

    /// The vector that a difference is added to.
    pub fn start(
        &self,
        rules: &Rules,
        recent: &Recent,
        list: usize,
        place: usize,
        wanted: i8,
    ) -> Vector {
        let neighbors = self.neighbors();
        let unit = neighbors[place].filter(|unit| unit.motion.sources[list] != NOTHING);
        let (source, vector) = match unit {
            Some(unit) => (unit.motion.sources[list], unit.motion.vectors[list]),
            None => self.nearest(rules, recent, &neighbors, list, wanted),
        };
        let vector = match source == wanted {
            true => vector,
            false => {
                let far = |source: i8| rules.time - rules.times[list][source as usize];
                scale(vector, ratio(far(wanted), far(source)))
            }
        };
        let half = (1 << place) >> 1;
        vector.map(|value| {
            let size = (i32::from(value).abs() + half) >> place << place;
            (if value < 0 { -size } else { size }) as i16
        })
    }

    /// The vectors on the left, above and above on the right, which the Baseline profile uses.
    pub fn simple(&self, list: usize) -> [Vector; 3] {
        let places = [(-1, 0), (0, -1), (self.width as isize, -1)];
        places.map(|(x, y)| {
            // Copies count only in the corner.
            let unit = self
                .get(x, y)
                .filter(|unit| !unit.is_intra && (x > 0 || !unit.is_copy));
            unit.map_or(Vector { x: 1, y: 1 }, |unit| unit.motion.vectors[list])
        })
    }

    /// A unit of a block that can turn, if there is one.
    fn turned(&self, x: isize, y: isize) -> Option<(&'a Unit, isize, isize)> {
        let unit = self.inter(x, y)?;
        (unit.turn > 0).then_some((unit, x, y))
    }

    /// Goes on with the motion of a block next to this one.
    fn continued(
        &self,
        tree_log: u32,
        (unit, x, y): (&Unit, isize, isize),
        list: usize,
        has_third: bool,
    ) -> Corners {
        let [start_x, start_y] = unit.start.map(usize::from);
        let (width, height) = (1usize << unit.logs[0], 1usize << unit.logs[1]);
        let (columns, rows) = (width / 4, height / 4);
        let corner = |x: usize, y: usize| {
            let vector = self.units[y * self.columns + x].motion.vectors[list];
            [i32::from(vector.x), i32::from(vector.y)]
        };
        debug_assert!(self.get(x, y).is_some());
        let (right, last) = (start_x + columns - 1, start_y + rows - 1);
        let bottom = [corner(start_x, last), corner(right, last)];
        let mut top = [corner(start_x, start_y), corner(right, start_y)];
        let mut base_y = 4 * start_y;
        // Only the last row is used from the row of largest blocks above.
        let end = base_y + height;
        let is_over = end % (1 << tree_log) == 0 && end == 4 * self.y;
        let down_from = top[0];
        if is_over {
            top = bottom;
            base_y = end;
        }
        let base = top[0];
        let slope = |other: [i32; 2], from: [i32; 2], log: u8| {
            [0, 1].map(|i| (other[i] - from[i]) << (7 - log))
        };
        let across = slope(top[1], base, unit.logs[0]);
        let down = match has_third && !is_over {
            true => slope(bottom[0], down_from, unit.logs[1]),
            false => [-across[1], across[0]],
        };
        let (x, y) = (
            4 * (self.x as i32 - start_x as i32),
            4 * self.y as i32 - base_y as i32,
        );
        let at = |x: i32, y: i32| {
            let value = |i: usize| {
                let value = across[i]
                    .wrapping_mul(x)
                    .wrapping_add(down[i].wrapping_mul(y));
                limit(round(value.wrapping_add(base[i] << 7), 7))
            };
            Vector {
                x: value(0),
                y: value(1),
            }
        };
        let (width, height) = (4 * self.width as i32, 4 * self.height as i32);
        let third = if has_third { at(x, y + height) } else { ZERO };
        [at(x, y), at(x + width, y), third]
    }

    /// The units near each corner, in the order in which they are tried.
    fn corner_units(&self) -> [[Option<&'a Unit>; 3]; 4] {
        let (width, height) = self.size();
        [
            [(-1, -1), (0, -1), (-1, 0)],
            [(width, -1), (width - 1, -1), (width, 0)],
            [(-1, height), (-1, height - 1), (-1, height)],
            [(width, height), (width, height - 1), (width, height)],
        ]
        .map(|places| places.map(|(x, y)| self.inter(x, y)))
    }

    /// The two models that differences are added to.
    pub fn starting_models(
        &self,
        tree_log: u32,
        list: usize,
        wanted: i8,
        has_third: bool,
    ) -> [Corners; 2] {
        let (width, height) = self.size();
        let mut models = [[ZERO; 3]; 2];
        let mut count = 0;
        let groups: [&[(isize, isize)]; 3] = [
            &[(-1, height), (-1, height - 1)],
            &[(width, -1), (width - 1, -1), (-1, -1)],
            &[(width, height), (width, height - 1)],
        ];
        for places in groups {
            let mut units = places.iter().filter_map(|&(x, y)| self.turned(x, y));
            let unit = units.find(|(unit, _, _)| unit.motion.sources[list] == wanted);
            if let Some(unit) = unit {
                models[count] = self.continued(tree_log, unit, list, has_third);
                count += 1;
                if count == 2 {
                    return models;
                }
            }
        }
        let corners = self.corner_units().map(|units| {
            let mut units = units.iter().flatten();
            let unit = units.find(|unit| unit.motion.sources[list] == wanted)?;
            Some(unit.motion.vectors[list])
        });
        let mut add = |model: Corners| {
            if let Some(target) = models.get_mut(count) {
                *target = model;
                count += 1;
            }
        };
        let [first, second, third, fourth] = corners;
        if let (Some(first), Some(second)) = (first, second)
            && (!has_third || third.is_some() || fourth.is_some())
        {
            let other = |last: Vector| {
                let sum = |last: i16, first: i16, second: i16| {
                    limit(i32::from(last) + i32::from(first) - i32::from(second))
                };
                Vector {
                    x: sum(last.x, first.x, second.x),
                    y: sum(last.y, first.y, second.y),
                }
            };
            let third = third.or(fourth.map(other)).unwrap_or(ZERO);
            add([first, second, third]);
        }
        for vector in [third.or(fourth), second, first].into_iter().flatten() {
            add([vector; 3]);
        }
        models
    }

    /// Models that can be used as they are.
    pub fn merge_models(&self, rules: &Rules) -> [Model; 5] {
        const EMPTY: Model = Model {
            corners: [[ZERO; 3]; 2],
            sources: [NOTHING; 2],
            has_third: false,
        };
        let (width, height) = self.size();
        let sides = self.sides();
        let places = match sides {
            [false, true] => [
                (width, height - 1),
                (0, -1),
                (-1, -1),
                (width, height),
                (width, -1),
            ],
            _ => [
                (-1, height - 1),
                (width - 1, -1),
                (width, -1),
                (-1, height),
                (-1, -1),
            ],
        };
        let mut units = places.map(|(x, y)| self.turned(x, y));
        // Each block counts once.
        for (number, others) in [(2, &[1][..]), (3, &[0]), (4, &[0, 1])] {
            let start = |unit: Option<(&Unit, isize, isize)>| unit.map(|(unit, _, _)| unit.start);
            let own = start(units[number]);
            if others.iter().any(|other| own == start(units[*other])) {
                units[number] = None;
            }
        }
        let mut models = [EMPTY; 5];
        let mut count = 0;
        for unit in units.into_iter().flatten().take(5) {
            let model = &mut models[count];
            model.has_third = unit.0.turn == 2;
            model.sources = unit.0.motion.sources;
            for list in 0..2 {
                if model.sources[list] != NOTHING {
                    let corners = self.continued(rules.tree_log, unit, list, model.has_third);
                    model.corners[list] = corners;
                }
            }
            count += 1;
        }
        let motions = self.corner_motions(rules, sides);
        for (number, corners) in [
            &[0, 1, 2][..],
            &[0, 1, 3],
            &[0, 2, 3],
            &[1, 2, 3],
            &[0, 1],
            &[0, 2],
        ]
        .iter()
        .enumerate()
        {
            if count == models.len() {
                break;
            }
            let mut model = EMPTY;
            model.has_third = corners.len() == 3;
            for list in 0..2 {
                let source = motions[corners[0]].sources[list];
                let is_same = |corner: &usize| motions[*corner].sources[list] == source;
                if source != NOTHING && corners.iter().all(is_same) {
                    model.sources[list] = source;
                    let vectors = motions.map(|motion| motion.vectors[list]);
                    model.corners[list] = self.complete(vectors, number);
                }
            }
            if model.sources != [NOTHING; 2] {
                models[count] = model;
                count += 1;
            }
        }
        models[count..].fill(Model {
            sources: [0, if rules.has_both { 0 } else { NOTHING }],
            ..EMPTY
        });
        models
    }

    /// Finds the first corners from the others.
    fn complete(&self, vectors: [Vector; 4], number: usize) -> Corners {
        let mut wide = vectors.map(|vector| [i32::from(vector.x), i32::from(vector.y)]);
        let other = |a: [i32; 2], b: [i32; 2], c: [i32; 2]| [0, 1].map(|i| a[i] + b[i] - c[i]);
        match number {
            1 => wide[2] = other(wide[3], wide[0], wide[1]),
            2 => wide[1] = other(wide[3], wide[0], wide[2]),
            3 => wide[0] = other(wide[1], wide[2], wide[3]),
            5 => {
                let shift = 7 + self.width.ilog2() - self.height.ilog2();
                let [first, _, third, _] = wide;
                let x = ((third[1] - first[1]) << shift).wrapping_add(first[0] << 7);
                let y = (first[1] << 7).wrapping_sub((third[0] - first[0]) << shift);
                wide[1] = [round(x, 7), round(y, 7)];
            }
            _ => {}
        }
        [0, 1, 2].map(|i| Vector {
            x: limit(wide[i][0]),
            y: limit(wide[i][1]),
        })
    }

    /// What is used at all four corners. Without a decoded block on a side, another picture helps.
    fn corner_motions(&self, rules: &Rules, sides: [bool; 2]) -> [Motion; 4] {
        let units = self.corner_units();
        let first = |units: &[Option<&Unit>; 3]| {
            let unit = units.iter().flatten().next();
            unit.map_or(NO_MOTION, |unit| unit.motion)
        };
        let mut motions = units.each_ref().map(first);
        let bottom = self.y + self.height;
        let is_same_row = self.is_same_row(rules, bottom);
        let tile = |x: usize, y: usize| self.units[y * self.columns + x].tile;
        let own = tile(self.x, self.y);
        let from_other = |x: usize| {
            let mut motion = self.find_other(rules, (x, bottom));
            if !rules.has_both {
                motion.sources[1] = NOTHING;
                motion.vectors[1] = ZERO;
            }
            motion
        };
        if !sides[0] {
            let has = self.x > 0
                && is_same_row
                && tile(self.x - 1, bottom) == own
                && tile(self.x - 1, self.y) == own;
            motions[2] = if has {
                from_other(self.x - 1)
            } else {
                NO_MOTION
            };
        }
        if !sides[1] {
            let right = self.x + self.width;
            let has = right < self.columns && is_same_row && tile(right & !1, bottom & !1) == own;
            motions[3] = if has { from_other(right) } else { NO_MOTION };
        }
        motions
    }
}
