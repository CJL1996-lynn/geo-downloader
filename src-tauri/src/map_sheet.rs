//! GB/T 13989-2012 new sheet numbering for 1:10,000 topographic maps.
//!
//! A 1:1,000,000 sheet is 4° × 6°. The 1:10,000 sheet divides it into a 96 × 96
//! grid (2′30″ × 3′45″). Row 001 is the northernmost row and column 001 is the
//! westernmost column. Each sheet owns its south and west edges; the north and
//! east edges belong to the next sheet. This scale is not a web-mercator zoom.

use serde_json::Value;

pub const STANDARD: &str = "GB/T 13989-2012";
pub const SCALE_DENOMINATOR: u32 = 10_000;
const ROWS: i64 = 96;
const COLS: i64 = 96;
const MILLI_ARCSEC_PER_DEG: i64 = 3_600_000;
const BAND_LAT: i64 = 4 * MILLI_ARCSEC_PER_DEG;
const BAND_LON: i64 = 6 * MILLI_ARCSEC_PER_DEG;
const LAT_STEP: i64 = BAND_LAT / ROWS;
const LON_STEP: i64 = BAND_LON / COLS;
const MAX_CANDIDATES: usize = 2_500;
const MAX_SHEETS: usize = 400;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SheetClip {
    FullFrame,
    Intersection,
}

#[derive(Debug, Clone, PartialEq)]
pub struct SheetFrame {
    pub number: String,
    pub west: f64,
    pub south: f64,
    pub east: f64,
    pub north: f64,
}

#[derive(Debug, Clone, PartialEq)]
pub struct SheetJob {
    pub frame: SheetFrame,
    /// `None` keeps the full standard frame. `Some` is the admin polygon clipped
    /// to that frame, in GeoJSON `[lng, lat]` order.
    pub rings: Option<Vec<Vec<[f64; 2]>>>,
}

#[derive(Debug, Clone, Copy)]
struct SheetId {
    lat_band: i64,
    lon_band: i64,
    row: i64,
    col: i64,
}

pub fn sheet_containing(lon: f64, lat: f64) -> Result<SheetFrame, String> {
    if !lon.is_finite()
        || !lat.is_finite()
        || !(-180.0..180.0).contains(&lon)
        || !(0.0..88.0).contains(&lat)
    {
        return Err("1:1 万图幅目前只支持北半球 0°–88°、经度 -180°–180° 以内的范围".into());
    }
    frame_from_id(sheet_id(lon, lat))
}

pub fn parse_sheet_number(number: &str) -> Result<SheetFrame, String> {
    let raw = number.trim().to_ascii_uppercase();
    let chars: Vec<char> = raw.chars().collect();
    if chars.len() != 10 || chars[3] != 'G' {
        return Err(format!("无法识别的 1:1 万图幅号: {number}"));
    }
    let lat_band = (chars[0] as u8).wrapping_sub(b'A') as i64;
    let lon_band = raw[1..3]
        .parse::<i64>()
        .map_err(|_| format!("无法识别的 1:1 万图幅号: {number}"))?
        - 1;
    let row = raw[4..7]
        .parse::<i64>()
        .map_err(|_| format!("无法识别的 1:1 万图幅号: {number}"))?;
    let col = raw[7..10]
        .parse::<i64>()
        .map_err(|_| format!("无法识别的 1:1 万图幅号: {number}"))?;
    if !(0..22).contains(&lat_band)
        || !(0..60).contains(&lon_band)
        || !(1..=ROWS).contains(&row)
        || !(1..=COLS).contains(&col)
    {
        return Err(format!("图幅号超出 GB/T 13989 的 1:1 万范围: {number}"));
    }
    frame_from_id(SheetId {
        lat_band,
        lon_band,
        row,
        col,
    })
}

pub fn polygons_from_geojson(value: &Value) -> Result<Vec<Vec<Vec<[f64; 2]>>>, String> {
    let mut polygons = Vec::new();
    collect_polygons(value, &mut polygons);
    if polygons.is_empty() {
        return Err("边界 GeoJSON 里没有可用的面".into());
    }
    Ok(polygons)
}

pub fn jobs_for_polygons(
    polygons: &[Vec<Vec<[f64; 2]>>],
    clip: SheetClip,
) -> Result<Vec<SheetJob>, String> {
    let (west, south, east, north) = polygon_bbox(polygons).ok_or("行政区边界为空")?;
    let candidates = candidate_sheets(west, south, east, north)?;
    let mut jobs = Vec::new();
    for id in candidates {
        let frame = frame_from_id(id)?;
        let rect = Rect {
            west: frame.west,
            south: frame.south,
            east: frame.east,
            north: frame.north,
        };
        if !polygons_intersect_rect(polygons, rect) {
            continue;
        }
        let rings = match clip {
            SheetClip::FullFrame => None,
            SheetClip::Intersection => {
                let clipped = clip_polygons(polygons, rect);
                if clipped.is_empty() {
                    continue;
                }
                Some(clipped)
            }
        };
        jobs.push(SheetJob { frame, rings });
        if jobs.len() > MAX_SHEETS {
            return Err(format!(
                "与该边界相交的 1:1 万图幅超过 {MAX_SHEETS} 幅。请改用更小的行政区，或不要对全省范围逐幅下载。"
            ));
        }
    }
    if jobs.is_empty() {
        return Err("这个边界没有落在任何 1:1 万标准图幅内".into());
    }
    Ok(jobs)
}

fn sheet_id(lon: f64, lat: f64) -> SheetId {
    let lat_m = milli_arcsec(lat);
    let lon_m = milli_arcsec(lon);
    let lat_band = lat_m.div_euclid(BAND_LAT);
    let lon_band = (lon_m + 180 * MILLI_ARCSEC_PER_DEG).div_euclid(BAND_LON);
    let north_m = (lat_band + 1) * BAND_LAT;
    let west_m = -180 * MILLI_ARCSEC_PER_DEG + lon_band * BAND_LON;
    let row = (north_m - lat_m + LAT_STEP - 1).div_euclid(LAT_STEP);
    let col = (lon_m - west_m).div_euclid(LON_STEP) + 1;
    SheetId {
        lat_band,
        lon_band,
        row,
        col,
    }
}

fn frame_from_id(id: SheetId) -> Result<SheetFrame, String> {
    if !(0..22).contains(&id.lat_band)
        || !(0..60).contains(&id.lon_band)
        || !(1..=ROWS).contains(&id.row)
        || !(1..=COLS).contains(&id.col)
    {
        return Err("坐标超出 1:1 万标准分幅范围".into());
    }
    let band_north = (id.lat_band + 1) * BAND_LAT;
    let band_west = -180 * MILLI_ARCSEC_PER_DEG + id.lon_band * BAND_LON;
    let north_m = band_north - (id.row - 1) * LAT_STEP;
    let south_m = north_m - LAT_STEP;
    let west_m = band_west + (id.col - 1) * LON_STEP;
    let east_m = west_m + LON_STEP;
    let letter = char::from(b'A' + id.lat_band as u8);
    Ok(SheetFrame {
        number: format!("{letter}{:02}G{:03}{:03}", id.lon_band + 1, id.row, id.col),
        west: from_milli(west_m),
        south: from_milli(south_m),
        east: from_milli(east_m),
        north: from_milli(north_m),
    })
}

fn candidate_sheets(west: f64, south: f64, east: f64, north: f64) -> Result<Vec<SheetId>, String> {
    if east <= west || north <= south {
        return Err("边界范围无效".into());
    }
    let south_m = milli_arcsec(south).clamp(0, 88 * MILLI_ARCSEC_PER_DEG - 1);
    let north_m = milli_arcsec(north).clamp(1, 88 * MILLI_ARCSEC_PER_DEG);
    let west_m =
        milli_arcsec(west).clamp(-180 * MILLI_ARCSEC_PER_DEG, 180 * MILLI_ARCSEC_PER_DEG - 1);
    let east_m =
        milli_arcsec(east).clamp(-180 * MILLI_ARCSEC_PER_DEG + 1, 180 * MILLI_ARCSEC_PER_DEG);
    let mut ids = Vec::new();
    let mut lat_band = south_m.div_euclid(BAND_LAT);
    let last_lat_band = (north_m - 1).div_euclid(BAND_LAT);
    while lat_band <= last_lat_band {
        let band_north = (lat_band + 1) * BAND_LAT;
        let band_south = lat_band * BAND_LAT;
        let overlap_south = south_m.max(band_south);
        let overlap_north = north_m.min(band_north);
        if overlap_north > overlap_south {
            let first_row = (band_north - (overlap_north - 1) + LAT_STEP - 1).div_euclid(LAT_STEP);
            let last_row = (band_north - overlap_south + LAT_STEP - 1).div_euclid(LAT_STEP);
            let mut lon_band = (west_m + 180 * MILLI_ARCSEC_PER_DEG).div_euclid(BAND_LON);
            let last_lon_band = (east_m - 1 + 180 * MILLI_ARCSEC_PER_DEG).div_euclid(BAND_LON);
            while lon_band <= last_lon_band {
                let band_west = -180 * MILLI_ARCSEC_PER_DEG + lon_band * BAND_LON;
                let band_east = band_west + BAND_LON;
                let overlap_west = west_m.max(band_west);
                let overlap_east = east_m.min(band_east);
                if overlap_east > overlap_west {
                    let first_col = (overlap_west - band_west).div_euclid(LON_STEP) + 1;
                    let last_col = (overlap_east - 1 - band_west).div_euclid(LON_STEP) + 1;
                    for row in first_row..=last_row {
                        for col in first_col..=last_col {
                            ids.push(SheetId {
                                lat_band,
                                lon_band,
                                row,
                                col,
                            });
                            if ids.len() > MAX_CANDIDATES {
                                return Err(format!(
                                    "这个范围会铺开超过 {MAX_CANDIDATES} 个 1:1 万图幅。请缩小到区县，不要对全省逐幅下载。"
                                ));
                            }
                        }
                    }
                }
                lon_band += 1;
            }
        }
        lat_band += 1;
    }
    if ids.is_empty() {
        return Err("边界没有落在可编号的 1:1 万图幅内".into());
    }
    Ok(ids)
}

fn milli_arcsec(deg: f64) -> i64 {
    (deg * MILLI_ARCSEC_PER_DEG as f64).round() as i64
}

fn from_milli(value: i64) -> f64 {
    value as f64 / MILLI_ARCSEC_PER_DEG as f64
}

fn polygon_bbox(polygons: &[Vec<Vec<[f64; 2]>>]) -> Option<(f64, f64, f64, f64)> {
    let mut west = f64::MAX;
    let mut south = f64::MAX;
    let mut east = f64::MIN;
    let mut north = f64::MIN;
    for ring in polygons.iter().filter_map(|poly| poly.first()) {
        for point in ring {
            west = west.min(point[0]);
            east = east.max(point[0]);
            south = south.min(point[1]);
            north = north.max(point[1]);
        }
    }
    (west < east && south < north).then_some((west, south, east, north))
}

fn collect_polygons(value: &Value, out: &mut Vec<Vec<Vec<[f64; 2]>>>) {
    match value.get("type").and_then(Value::as_str) {
        Some("FeatureCollection") => {
            if let Some(features) = value.get("features").and_then(Value::as_array) {
                for feature in features {
                    collect_polygons(feature, out);
                }
            }
        }
        Some("Feature") => {
            if let Some(geometry) = value.get("geometry") {
                collect_polygons(geometry, out);
            }
        }
        Some("Polygon") => {
            if let Some(polygon) = coords_to_polygon(value.get("coordinates")) {
                out.push(polygon);
            }
        }
        Some("MultiPolygon") => {
            if let Some(parts) = value.get("coordinates").and_then(Value::as_array) {
                for part in parts {
                    if let Some(polygon) = coords_to_polygon(Some(part)) {
                        out.push(polygon);
                    }
                }
            }
        }
        _ => {}
    }
}

fn coords_to_polygon(value: Option<&Value>) -> Option<Vec<Vec<[f64; 2]>>> {
    let rings = value?.as_array()?;
    let polygon: Vec<Vec<[f64; 2]>> = rings
        .iter()
        .filter_map(coords_to_ring)
        .filter(|ring| ring.len() >= 4)
        .collect();
    (!polygon.is_empty()).then_some(polygon)
}

fn coords_to_ring(value: &Value) -> Option<Vec<[f64; 2]>> {
    let points = value.as_array()?;
    let ring: Vec<[f64; 2]> = points
        .iter()
        .filter_map(|point| {
            let pair = point.as_array()?;
            Some([pair.first()?.as_f64()?, pair.get(1)?.as_f64()?])
        })
        .collect();
    (ring.len() >= 3).then_some(close_ring(ring))
}

fn close_ring(mut ring: Vec<[f64; 2]>) -> Vec<[f64; 2]> {
    if ring.first() != ring.last() {
        if let Some(first) = ring.first().copied() {
            ring.push(first);
        }
    }
    ring
}

#[derive(Clone, Copy)]
struct Rect {
    west: f64,
    south: f64,
    east: f64,
    north: f64,
}

fn polygons_intersect_rect(polygons: &[Vec<Vec<[f64; 2]>>], rect: Rect) -> bool {
    polygons.iter().any(|poly| {
        poly.first()
            .is_some_and(|outer| ring_intersects_rect(outer, rect))
    })
}

fn ring_intersects_rect(ring: &[[f64; 2]], rect: Rect) -> bool {
    if ring.iter().any(|point| point_in_rect(*point, rect)) {
        return true;
    }
    let corners = [
        [rect.west, rect.south],
        [rect.east, rect.south],
        [rect.east, rect.north],
        [rect.west, rect.north],
    ];
    if corners
        .into_iter()
        .any(|corner| point_in_ring(corner, ring))
    {
        return true;
    }
    let rect_edges = [
        (corners[0], corners[1]),
        (corners[1], corners[2]),
        (corners[2], corners[3]),
        (corners[3], corners[0]),
    ];
    ring.windows(2).any(|edge| {
        rect_edges
            .iter()
            .any(|(a, b)| segments_intersect(edge[0], edge[1], *a, *b))
    })
}

fn point_in_rect(point: [f64; 2], rect: Rect) -> bool {
    point[0] >= rect.west
        && point[0] <= rect.east
        && point[1] >= rect.south
        && point[1] <= rect.north
}

fn point_in_ring(point: [f64; 2], ring: &[[f64; 2]]) -> bool {
    let mut inside = false;
    let mut previous = match ring.last() {
        Some(point) => *point,
        None => return false,
    };
    for current in ring {
        let intersect = ((current[1] > point[1]) != (previous[1] > point[1]))
            && (point[0]
                < (previous[0] - current[0]) * (point[1] - current[1])
                    / (previous[1] - current[1])
                    + current[0]);
        if intersect {
            inside = !inside;
        }
        previous = *current;
    }
    inside
}

fn segments_intersect(a: [f64; 2], b: [f64; 2], c: [f64; 2], d: [f64; 2]) -> bool {
    fn cross(p: [f64; 2], q: [f64; 2], r: [f64; 2]) -> f64 {
        (q[0] - p[0]) * (r[1] - p[1]) - (q[1] - p[1]) * (r[0] - p[0])
    }
    fn on_segment(p: [f64; 2], q: [f64; 2], r: [f64; 2]) -> bool {
        q[0] >= p[0].min(r[0]) - 1e-12
            && q[0] <= p[0].max(r[0]) + 1e-12
            && q[1] >= p[1].min(r[1]) - 1e-12
            && q[1] <= p[1].max(r[1]) + 1e-12
    }
    let d1 = cross(c, d, a);
    let d2 = cross(c, d, b);
    let d3 = cross(a, b, c);
    let d4 = cross(a, b, d);
    if ((d1 > 0.0 && d2 < 0.0) || (d1 < 0.0 && d2 > 0.0))
        && ((d3 > 0.0 && d4 < 0.0) || (d3 < 0.0 && d4 > 0.0))
    {
        return true;
    }
    d1.abs() <= 1e-12 && on_segment(c, a, d)
        || d2.abs() <= 1e-12 && on_segment(c, b, d)
        || d3.abs() <= 1e-12 && on_segment(a, c, b)
        || d4.abs() <= 1e-12 && on_segment(a, d, b)
}

fn clip_polygons(polygons: &[Vec<Vec<[f64; 2]>>], rect: Rect) -> Vec<Vec<[f64; 2]>> {
    polygons
        .iter()
        .flat_map(|poly| poly.iter())
        .map(|ring| clip_ring(ring, rect))
        .filter(|ring| ring.len() >= 4 && ring_area(ring).abs() > 1e-12)
        .collect()
}

fn ring_area(ring: &[[f64; 2]]) -> f64 {
    ring.windows(2)
        .map(|edge| edge[0][0] * edge[1][1] - edge[1][0] * edge[0][1])
        .sum::<f64>()
        * 0.5
}

fn clip_ring(ring: &[[f64; 2]], rect: Rect) -> Vec<[f64; 2]> {
    let mut output: Vec<[f64; 2]> = ring
        .iter()
        .copied()
        .filter(|point| point[0].is_finite() && point[1].is_finite())
        .collect();
    if output.len() >= 2 && output.first() == output.last() {
        output.pop();
    }
    for edge in [
        ClipEdge::West,
        ClipEdge::East,
        ClipEdge::South,
        ClipEdge::North,
    ] {
        if output.is_empty() {
            break;
        }
        let input = std::mem::take(&mut output);
        let mut previous = input[input.len() - 1];
        for current in input {
            let current_in = edge.inside(current, rect);
            let previous_in = edge.inside(previous, rect);
            if current_in {
                if !previous_in {
                    output.push(edge.intersect(previous, current, rect));
                }
                output.push(current);
            } else if previous_in {
                output.push(edge.intersect(previous, current, rect));
            }
            previous = current;
        }
    }
    close_ring(output)
}

#[derive(Clone, Copy)]
enum ClipEdge {
    West,
    East,
    South,
    North,
}

impl ClipEdge {
    fn inside(self, point: [f64; 2], rect: Rect) -> bool {
        match self {
            Self::West => point[0] >= rect.west,
            Self::East => point[0] <= rect.east,
            Self::South => point[1] >= rect.south,
            Self::North => point[1] <= rect.north,
        }
    }

    fn intersect(self, start: [f64; 2], end: [f64; 2], rect: Rect) -> [f64; 2] {
        let dx = end[0] - start[0];
        let dy = end[1] - start[1];
        match self {
            Self::West | Self::East => {
                let x = if matches!(self, Self::West) {
                    rect.west
                } else {
                    rect.east
                };
                let t = if dx.abs() < 1e-15 {
                    0.0
                } else {
                    (x - start[0]) / dx
                };
                [x, start[1] + dy * t]
            }
            Self::South | Self::North => {
                let y = if matches!(self, Self::South) {
                    rect.south
                } else {
                    rect.north
                };
                let t = if dy.abs() < 1e-15 {
                    0.0
                } else {
                    (y - start[1]) / dy
                };
                [start[0] + dx * t, y]
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn million_sheet_for_beijing_and_chongqing_matches_the_standard_grid() {
        let beijing = sheet_containing(116.4, 39.9).unwrap();
        assert!(beijing.number.starts_with("J50G"), "{}", beijing.number);
        let chongqing = sheet_containing(106.4, 29.8).unwrap();
        assert!(chongqing.number.starts_with("H48G"), "{}", chongqing.number);
    }

    #[test]
    fn northwest_corner_of_h51_is_sheet_h51g001001_and_roundtrips() {
        let frame = sheet_containing(120.01, 31.99).unwrap();
        assert_eq!(frame.number, "H51G001001");
        assert!((frame.west - 120.0).abs() < 1e-9);
        assert!((frame.north - 32.0).abs() < 1e-9);
        assert!((frame.east - (120.0 + 6.0 / 96.0)).abs() < 1e-9);
        assert!((frame.south - (32.0 - 4.0 / 96.0)).abs() < 1e-9);
        let parsed = parse_sheet_number("h51g001001").unwrap();
        assert_eq!(parsed.number, frame.number);
        assert!((parsed.south - frame.south).abs() < 1e-9);
        let again = sheet_containing(
            (frame.west + frame.east) / 2.0,
            (frame.south + frame.north) / 2.0,
        )
        .unwrap();
        assert_eq!(again.number, frame.number);
    }

    #[test]
    fn shared_edges_belong_to_the_northern_and_eastern_sheet() {
        let north_edge = sheet_containing(120.01, 32.0).unwrap();
        assert!(north_edge.number.starts_with('I'), "{}", north_edge.number);
        let east_edge = sheet_containing(120.0 + 6.0 / 96.0, 31.99).unwrap();
        assert_eq!(east_edge.number, "H51G001002");
        let west_edge = sheet_containing(120.0, 31.99).unwrap();
        assert_eq!(west_edge.number, "H51G001001");
    }

    #[test]
    fn ninety_six_by_ninety_six_sheets_cover_one_million_sheet_without_gaps() {
        let mut count = 0;
        let mut previous_north = 32.0;
        for row in 1..=96 {
            for col in 1..=96 {
                let lon = 120.0 + (col as f64 - 0.5) * (6.0 / 96.0);
                let lat = 32.0 - (row as f64 - 0.5) * (4.0 / 96.0);
                let frame = sheet_containing(lon, lat).unwrap();
                assert_eq!(frame.number, format!("H51G{row:03}{col:03}"));
                count += 1;
            }
            let south_edge = sheet_containing(120.01, previous_north - 4.0 / 96.0).unwrap();
            assert!(south_edge.number.ends_with(&format!("{row:03}001")) || row == 96);
            previous_north -= 4.0 / 96.0;
        }
        assert_eq!(count, 96 * 96);
        let southeast = sheet_containing(125.999, 28.0001).unwrap();
        assert_eq!(southeast.number, "H51G096096");
    }

    #[test]
    fn rectangle_over_four_sheets_returns_those_sheets_for_both_clip_modes() {
        let polygons = four_sheet_polygons();
        let full = jobs_for_polygons(&polygons, SheetClip::FullFrame).unwrap();
        let clipped = jobs_for_polygons(&polygons, SheetClip::Intersection).unwrap();
        let mut numbers: Vec<_> = full.iter().map(|job| job.frame.number.as_str()).collect();
        numbers.sort();
        assert_eq!(
            numbers,
            ["H51G001001", "H51G001002", "H51G002001", "H51G002002"]
        );
        assert!(full.iter().all(|job| job.rings.is_none()));
        assert_eq!(clipped.len(), 4);
        assert!(clipped
            .iter()
            .all(|job| job.rings.as_ref().is_some_and(|rings| !rings.is_empty())));
    }

    #[test]
    fn scale_words_are_not_part_of_the_sheet_number_parser() {
        assert!(parse_sheet_number("1:10000").is_err());
        assert!(parse_sheet_number("10000").is_err());
    }

    fn four_sheet_polygons() -> Vec<Vec<Vec<[f64; 2]>>> {
        let west = 120.0 + 1e-5;
        let east = 120.0 + 2.0 * (6.0 / 96.0) - 1e-5;
        let north = 32.0 - 1e-5;
        let south = 32.0 - 2.0 * (4.0 / 96.0) + 1e-5;
        vec![vec![vec![
            [west, south],
            [east, south],
            [east, north],
            [west, north],
            [west, south],
        ]]]
    }
}
