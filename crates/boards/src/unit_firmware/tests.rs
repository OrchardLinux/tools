use super::*;
use crate::data::apfs::tests::{behind_encrypted, Fixture};
use std::collections::HashMap;

/// Volumes held in memory: (volume, path) to bytes; directories are what
/// the paths imply.
#[derive(Default)]
struct Fake(HashMap<(String, String), Vec<u8>>, Vec<String>);

impl Fake {
    fn with(mut self, volume: &str, path: &str, data: &[u8]) -> Fake {
        self.0.insert((volume.into(), path.into()), data.to_vec());
        self
    }
}

impl Volumes for Fake {
    fn list(&mut self, volume: &str, path: &str) -> Result<Vec<DirEntry>> {
        let prefix = format!("{}/", path.trim_end_matches('/'));
        let mut out: Vec<DirEntry> = self
            .0
            .keys()
            .filter(|(v, p)| v == volume && p.starts_with(&prefix) && !p[prefix.len()..].contains('/'))
            .map(|(_, p)| DirEntry { name: p[prefix.len()..].to_owned(), inode: 0, kind: EntryKind::File })
            .collect();
        out.sort_by(|a, b| a.name.cmp(&b.name));
        Ok(out)
    }

    fn read(&mut self, volume: &str, path: &str, _limit: u64) -> Result<Vec<u8>> {
        self.1.push(format!("{volume}:{path}"));
        self.0
            .get(&(volume.to_owned(), path.to_owned()))
            .cloned()
            .ok_or_else(|| Error::new(Code::NotFound, format!("no {path} in {volume}")))
    }
}

const RECIPE: &str = r#"{"schema": 2, "ipsw": {}, "inputs": {}, "outputs": [],
  "unit": {
    "inputs": {
      "bbticket.der": {"volume": "Preboot", "active": true,
                       "path": "usr/local/standalone/firmware/Baseband/Mav10/bbticket.der"},
      "efs1.bin": {"volume": "Baseband Data", "path": "bbfs/efs1.bin"},
      "bbpv": {"volume": "Hardware", "path": "FactoryData/System/Library/Caches/com.apple.factorydata/bbpv-*"},
      "bbcl": {"volume": "Hardware", "path": "FactoryData/System/Library/Caches/com.apple.factorydata/bbcl-*"}
    },
    "outputs": [
      {"destination": "lib/firmware/apple/mav10/bbticket.der", "steps": [{"step": "copy@1", "input": "bbticket.der"}]},
      {"destination": "lib/firmware/apple/mav10/efs1.bin", "steps": [{"step": "copy@1", "input": "efs1.bin"}]},
      {"destination": "lib/firmware/apple/mav10/bbpv.mbn", "steps": [
        {"step": "img4-payload@1", "input": "bbpv", "kind": "bbpv"},
        {"step": "mav10-image@1", "magic": "50524f56", "load": "01190000"}]},
      {"destination": "lib/firmware/apple/mav10/bbcl.mbn", "steps": [
        {"step": "mav10-image@1", "input": "bbcl", "magic": "43414c00", "load": "00500000"}]}
    ]
  }}"#;

const FACTORY: &str = "/FactoryData/System/Library/Caches/com.apple.factorydata";

/// DER: a tag, a length, the body.
fn tlv(tag: u8, body: &[u8]) -> Vec<u8> {
    let mut out = vec![tag];
    match body.len() {
        n if n < 0x80 => out.push(n as u8),
        n if n < 0x100 => out.extend([0x81, n as u8]),
        n => out.extend([0x82, (n >> 8) as u8, n as u8]),
    }
    out.extend_from_slice(body);
    out
}

fn im4p(kind: &[u8; 4], payload: &[u8]) -> Vec<u8> {
    let body = [
        tlv(der::IA5_STRING, b"IM4P"),
        tlv(der::IA5_STRING, kind),
        tlv(der::IA5_STRING, b"1.0"),
        tlv(der::OCTET_STRING, payload),
    ]
    .concat();
    tlv(der::SEQUENCE, &body)
}

fn img4(inner: &[u8]) -> Vec<u8> {
    let manifest = tlv(0xa1, &tlv(der::SEQUENCE, &tlv(der::IA5_STRING, b"IM4M")));
    tlv(der::SEQUENCE, &[tlv(der::IA5_STRING, b"IMG4"), inner.to_vec(), manifest].concat())
}

fn phone() -> Fake {
    Fake::default()
        .with("Preboot", "/active", b"ABCD1234\n")
        .with("Preboot", "/ABCD1234/usr/local/standalone/firmware/Baseband/Mav10/bbticket.der", b"ticket")
        .with("Preboot", "/OLDER/usr/local/standalone/firmware/Baseband/Mav10/bbticket.der", b"old ticket")
        .with("Baseband Data", "/bbfs/efs1.bin", b"efs")
        .with("Hardware", &format!("{FACTORY}/bbpv-0123abcd"), &img4(&im4p(b"bbpv", &[7; 801])))
        .with("Hardware", &format!("{FACTORY}/bbcl-4567ef01"), b"calibration")
        .with("Hardware", &format!("{FACTORY}/other-1"), b"x")
}

fn header(magic: u32, load: u32, size: u32) -> Vec<u8> {
    [magic, 3, 0, load, size, size, 0, 0, 0, 0].iter().flat_map(|w| w.to_le_bytes()).collect()
}

#[test]
fn copies_the_phones_files_and_makes_the_loaders_images() {
    let unit = parse(RECIPE).unwrap().unwrap();
    let mut volumes = phone();
    let files = build(&unit, &read_inputs(&unit, &mut volumes).unwrap()).unwrap();
    let files: BTreeMap<_, _> = files.into_iter().collect();
    assert_eq!(files["lib/firmware/apple/mav10/bbticket.der"], b"ticket");
    assert_eq!(files["lib/firmware/apple/mav10/efs1.bin"], b"efs");
    assert_eq!(
        files["lib/firmware/apple/mav10/bbpv.mbn"],
        [header(0x5052_4f56, 0x0119_0000, 801), vec![7; 801]].concat()
    );
    assert_eq!(
        files["lib/firmware/apple/mav10/bbcl.mbn"],
        [header(0x4341_4c00, 0x0050_0000, 11), b"calibration".to_vec()].concat()
    );
    // The active directory's ticket, read once.
    assert_eq!(volumes.1.iter().filter(|r| r.as_str() == "Preboot:/active").count(), 1);
}

#[test]
fn a_bare_im4p_works_too_and_its_type_is_checked() {
    let bare = im4p(b"bbpv", b"payload");
    assert_eq!(run(&Step::Img4Payload { kind: *b"bbpv" }, &bare).unwrap(), b"payload");
    assert!(run(&Step::Img4Payload { kind: *b"bbcl" }, &img4(&bare)).is_err());
    assert!(run(&Step::Img4Payload { kind: *b"bbpv" }, b"not der").is_err());
}

#[test]
fn every_file_or_none() {
    let unit = parse(RECIPE).unwrap().unwrap();
    // Two files match bbpv-*.
    let mut two = phone().with("Hardware", &format!("{FACTORY}/bbpv-ffff"), b"y");
    let error = read_inputs(&unit, &mut two).unwrap_err().to_string();
    assert!(error.contains("2 files match"), "{error}");
    // No efs.
    let mut volumes = phone();
    volumes.0.remove(&("Baseband Data".to_owned(), "/bbfs/efs1.bin".to_owned()));
    assert!(read_inputs(&unit, &mut volumes).is_err());
    // An active file that names no directory.
    for active in [&b""[..], b"../x", b"a/b"] {
        let mut volumes = phone().with("Preboot", "/active", active);
        assert!(read_inputs(&unit, &mut volumes).is_err());
    }
}

#[test]
fn a_recipe_without_a_unit_section_has_none() {
    assert_eq!(parse(r#"{"schema": 2, "inputs": {}}"#).unwrap(), None);
}

#[test]
fn recipe_mistakes_are_refused() {
    let with = |inputs: &str, outputs: &str| {
        parse(&format!(r#"{{"unit": {{"inputs": {inputs}, "outputs": {outputs}}}}}"#))
    };
    let input = r#"{"a": {"volume": "Hardware", "path": "dir/a-*"}}"#;
    let copy = |dest: &str| format!(r#"[{{"destination": "{dest}", "steps": [{{"step": "copy@1", "input": "a"}}]}}]"#);
    assert!(with(input, &copy("lib/firmware/a")).is_ok());
    // Destinations outside lib/firmware or with dots.
    assert!(with(input, &copy("etc/a")).is_err());
    assert!(with(input, &copy("lib/firmware/../a")).is_err());
    // Paths: absolute, dotted, a star outside the last part, two stars, a bare star.
    for path in ["/dir/a", "dir/../a", "d*r/a", "dir/a*b*", "dir/*"] {
        let input = format!(r#"{{"a": {{"volume": "Hardware", "path": "{path}"}}}}"#);
        assert!(with(&input, &copy("lib/firmware/a")).is_err(), "{path}");
    }
    // Unknown fields, inputs, steps and parameters; a later step with an input.
    assert!(with(r#"{"a": {"volume": "V", "path": "a", "sha256": "00"}}"#, &copy("lib/firmware/a")).is_err());
    let steps = |steps: &str| with(input, &format!(r#"[{{"destination": "lib/firmware/a", "steps": {steps}}}]"#));
    assert!(steps(r#"[{"step": "copy@1", "input": "b"}]"#).is_err());
    assert!(steps(r#"[{"step": "gunzip@1", "input": "a"}]"#).is_err());
    assert!(steps(r#"[{"step": "copy@1", "input": "a", "level": 1}]"#).is_err());
    assert!(steps(r#"[{"step": "copy@1", "input": "a"}, {"step": "copy@1", "input": "a"}]"#).is_err());
    assert!(steps(r#"[{"step": "mav10-image@1", "input": "a", "magic": "4341", "load": "00500000"}]"#).is_err());
    assert!(steps(r#"[{"step": "img4-payload@1", "input": "a", "kind": "bbpvx"}]"#).is_err());
    assert!(steps(r#"[]"#).is_err());
    assert!(with(input, "[]").is_err());
}

/// The same reads through the APFS reader, on a container built in memory.
#[test]
fn reads_through_a_real_container() {
    let mut fixture = Fixture::new().named("Hardware");
    fixture.file("bbcl-1234", b"calibration");
    fixture.file("bbpv-1234", b"other");
    let mut container = Container::open(behind_encrypted(fixture.build())).unwrap();
    let unit = parse(
        r#"{"unit": {"inputs": {"bbcl": {"volume": "Hardware", "path": "dir/bbcl-*"}},
            "outputs": [{"destination": "lib/firmware/apple/mav10/bbcl.mbn",
                         "steps": [{"step": "copy@1", "input": "bbcl"}]}]}}"#,
    )
    .unwrap()
    .unwrap();
    let inputs = read_inputs(&unit, &mut container).unwrap();
    assert_eq!(inputs["bbcl"], b"calibration");
    let missing = parse(
        r#"{"unit": {"inputs": {"t": {"volume": "Preboot", "active": true, "path": "t"}},
            "outputs": [{"destination": "lib/firmware/t", "steps": [{"step": "copy@1", "input": "t"}]}]}}"#,
    )
    .unwrap()
    .unwrap();
    assert!(read_inputs(&missing, &mut container).is_err());
}

/// A made-up `HmCl` payload: `used` names the record in use, whose every
/// byte says where it is, so that a wrong offset shows.
fn hmcl(used: u8, gains: u8) -> Vec<u8> {
    let mut data = vec![0; 0x4c + 2 * 0x13d8];
    data[..4].copy_from_slice(b"lCmH");
    data[10] = used;
    data[16] = 0x23;
    let start = 0x4c + usize::from(used - 1) * 0x13d8;
    for (i, b) in data[start..start + 0x13d8].iter_mut().enumerate() {
        *b = i as u8;
    }
    data[start + 4] = 4;
    data[start + 5] = gains;
    data
}

#[test]
fn the_light_sensors_calibration_takes_the_record_in_use() {
    let one = run(&Step::AopAlsCalibration, &hmcl(1, 8)).unwrap();
    assert_eq!(one, run(&Step::AopAlsCalibration, &hmcl(2, 8)).unwrap());
    assert_eq!(one.len(), 0x91);
    let mut want = vec![1, 2, 0, 0, 0, 0, 0, 0, 0, 1, 0x91, 0, 18, 19, 6, 7, 8, 9, 10, 11, 14, 15, 16, 4, 8];
    want.extend(164..180);
    want.extend(188..196);
    for i in 0..4u8 {
        want.extend([152 + i, 140 + 2 * i, 141 + 2 * i, 128 + 2 * i, 129 + 2 * i, 158 + i]);
        want.extend(20 + 18 * i..36 + 18 * i);
        want.extend([0, 0]); // the ninth gain, which this one doesn't have
    }
    assert_eq!(one, want);
}

#[test]
fn another_light_sensors_calibration_is_refused() {
    let refused = |change: &dyn Fn(&mut Vec<u8>)| {
        let mut data = hmcl(2, 9);
        assert!(aop_als_calibration(&data).is_ok());
        change(&mut data);
        aop_als_calibration(&data).unwrap_err().to_string()
    };
    let record = 0x4c + 0x13d8;
    assert!(refused(&|d| d[0] = 0).contains("header"));
    assert!(refused(&|d| d.truncate(3)).contains("header"));
    assert!(refused(&|d| d[16] = 0x21).contains("0x21"));
    assert!(refused(&|d| d[10] = 0).contains("record"));
    assert!(refused(&|d| d[10] = 3).contains("record"));
    assert!(refused(&|d| d.truncate(record + 200)).contains("record"));
    assert!(refused(&|d| d[record + 4] = 5).contains("channels"));
    assert!(refused(&|d| d[record + 5] = 0).contains("gains"));
    assert!(refused(&|d| d[record + 5] = 10).contains("gains"));
    assert!(refused(&|d| d[record..].iter_mut().skip(164).for_each(|b| *b = 0)).contains("empty"));
}

/// Each directory's files are taken together, but not with another's.
#[test]
fn a_directory_without_its_files_does_not_keep_anothers_from_being_copied() {
    let (before, after) = RECIPE.rsplit_once(r#""outputs": ["#).unwrap();
    let recipe = before.replacen(
        r#""efs1.bin": {"#,
        r#""HmCl": {"volume": "Hardware", "path": "FactoryData/HmCl-*"}, "efs1.bin": {"#,
        1,
    ) + r#""outputs": [{"destination": "lib/firmware/apple/aop-als-cal.bin", "steps": [
            {"step": "img4-payload@1", "input": "HmCl", "kind": "HmCl"}, {"step": "aop-als-calibration@1"}]},"#
        + after;
    let unit = parse(&recipe).unwrap().unwrap();
    let groups = unit.groups();
    let dirs: Vec<&str> = groups.iter().map(|(dir, _)| dir.as_str()).collect();
    assert_eq!(dirs, ["lib/firmware/apple", "lib/firmware/apple/mav10"]);
    assert_eq!(groups[0].1.inputs.keys().collect::<Vec<_>>(), ["HmCl"]);
    assert_eq!((groups[1].1.inputs.len(), groups[1].1.outputs.len()), (4, 4));

    // This phone has the modem's files only; the next has both.
    let made = |group: &Unit, phone: &mut Fake| read_inputs(group, phone).and_then(|i| build(group, &i));
    assert!(made(&groups[0].1, &mut phone()).is_err());
    assert_eq!(made(&groups[1].1, &mut phone()).unwrap().len(), 4);
    let mut both = phone().with("Hardware", "/FactoryData/HmCl-01", &img4(&im4p(b"HmCl", &hmcl(2, 8))));
    let files = made(&groups[0].1, &mut both).unwrap();
    assert_eq!((files[0].0.as_str(), files[0].1.len()), ("lib/firmware/apple/aop-als-cal.bin", 0x91));
}
