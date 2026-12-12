//! "Wabbel Must Go!": the complete walkthrough.

use gaukler::app::Engine;
use gaukler::cli::Options;
use std::path::PathBuf;

fn engine(test: Option<&str>) -> Engine {
    let opts = Options {
        game_dir: PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("games/wabbel"),
        headless: true,
        test: test.map(str::to_string),
        ..Default::default()
    };
    Engine::new(&opts).expect("engine starts")
}

#[test]
fn wabbel_walkthrough_passes() {
    let mut e = engine(Some("walkthrough"));
    assert!(e.script.is_some(), "scripts load: {:?}", e.console);
    let code = gaukler::headless::run_test(&mut e, "walkthrough").unwrap();
    assert_eq!(code, 0);
    assert_eq!(e.game.world.vars.get("gameWon"), Some(&serde_json::Value::Bool(true)));
    // no script errors on the way
    let errors: Vec<_> = e.console.iter().filter(|m| m.is_error()).collect();
    assert!(errors.is_empty(), "{errors:#?}");
}

#[test]
fn heroes_look_at_and_talk_to_each_other() {
    let mut e = engine(Some("heroChats"));
    let code = gaukler::headless::run_test(&mut e, "heroChats").unwrap();
    assert_eq!(code, 0);
    let errors: Vec<_> = e.console.iter().filter(|m| m.is_error()).collect();
    assert!(errors.is_empty(), "{errors:#?}");
}

#[test]
fn every_room_object_has_geometry_and_every_exit_leads_somewhere() {
    let e = engine(None);
    let warnings: Vec<&String> = e
        .console
        .iter()
        .map(|m| &m.text)
        .filter(|l| l.contains("no hotspot") || l.contains("exit to unknown") || l.contains("not defined"))
        .collect();
    assert!(warnings.is_empty(), "{warnings:#?}");
    assert_eq!(e.game.defs.rooms.len(), 8);
}

/// Walk-to points and spawns must be reachable: inside some walk area (enabled or not) and outside its holes.
#[test]
fn walk_targets_and_spawns_lie_on_walk_areas() {
    use gaukler::gfx::{Point, point_in_polygon};
    use gaukler::room::RoomData;
    let dir = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("games/wabbel/rooms");
    let mut bad = Vec::new();
    for entry in std::fs::read_dir(&dir).unwrap() {
        let path = entry.unwrap().path();
        let room = path.file_name().unwrap().to_string_lossy().replace(".room.json", "");
        let data = RoomData::load(&path).unwrap();
        let on_area = |p: &Point| {
            let (x, y) = (p.0 as f32 + 0.5, p.1 as f32 + 0.5);
            data.walk_areas.iter().any(|a| {
                point_in_polygon(&a.outer, x, y) && !a.holes.iter().any(|h| point_in_polygon(h, x, y))
            })
        };
        for (id, o) in &data.objects {
            if let Some(p) = &o.walk_to
                && !on_area(p)
            {
                bad.push(format!("{room}: walkTo of {id} at {p:?}"));
            }
        }
        for (id, s) in &data.spawns {
            if !on_area(&s.pos) {
                bad.push(format!("{room}: spawn {id} at {:?}", s.pos));
            }
        }
    }
    assert!(bad.is_empty(), "{bad:#?}");
}

#[test]
fn a_hotspot_within_a_larger_one_wins() {
    use gaukler::game::Target;
    let mut e = engine(None);
    assert_eq!(e.game.world.room, "marketSquare");
    // the notice board stands in front of the town hall, whose hotspot overlaps it
    let hit = |e: &mut Engine, x, y| e.game.hit_test(&mut e.assets, x, y);
    assert_eq!(hit(&mut e, 150, 75), Some(Target::Object("noticeBoard".into())));
    assert_eq!(hit(&mut e, 100, 50), Some(Target::Object("townHall".into())));
}
