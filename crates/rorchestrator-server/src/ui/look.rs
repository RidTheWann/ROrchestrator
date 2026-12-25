//! How the dashboard looks: brightness, colours, wallpaper, pet and effects. Kept in the
//! settings, so that the browser and the desktop program look the same.
use super::*;
use pages::kit;

/// Nothing chosen: neutral surfaces, soft light behind the frames, and no pet.
const PLAIN: &str = "plain";
/// The name in the settings and in `ui/css/00-tokens.css`, and what people read.
const THEMES: [(&str, &str); 9] = [
    (PLAIN, "Default"),
    ("lagoon", "Lagoon"),
    ("sky", "Sky"),
    ("forest", "Forest"),
    ("honey", "Honey"),
    ("ember", "Ember"),
    ("sakura", "Sakura"),
    ("dusk", "Dusk"),
    ("graphite", "Graphite"),
];
const PETS: [(&str, &str, &str); 4] = [
    ("drop", "Droplet", include_str!("../../ui/pets/drop.svg")),
    ("cat", "Cat", include_str!("../../ui/pets/cat.svg")),
    ("robot", "Robot", include_str!("../../ui/pets/robot.svg")),
    ("duck", "Duck", include_str!("../../ui/pets/duck.svg")),
];
const EFFECTS: [(&str, &str, &str); 4] = [
    ("auto", "Automatic", "Fits this computer."),
    ("full", "Full glass", "Drawn by the graphics card. Takes more memory."),
    ("light", "Simple glass", "Glass without blur. For older computers."),
    ("off", "Off", "Plain surfaces, nothing moves."),
];
const WALLS: [(&str, &str); 4] = [("none", "None"), (GLOW, "Soft light"), ("scene", "Drawing"), ("own", "Your picture")];
/// Drawn by `ui/css/shell.css` alone, without a blur.
const GLOW: &str = "glow";
const SCENE: &str = include_str!("../../ui/html/scene.svg");

pub(super) struct Look {
    theme: &'static str,
    pet: Option<&'static (&'static str, &'static str, &'static str)>,
    effects: &'static str,
    wall: &'static str,
    /// Nobody chose a wallpaper, so it goes with the theme.
    follows: bool,
    sharp: bool,
}

impl Look {
    /// Only known names leave this function, whatever the settings hold.
    pub fn load() -> Look {
        let saved = crate::settings().unwrap_or_default();
        let saved = saved.at("appearance");
        let text = |key: &str| saved.at(key).text();
        let theme = THEMES.iter().find(|t| t.0 == text("theme")).map_or(PLAIN, |t| t.0);
        let chosen = WALLS.iter().find(|w| w.0 == text("wallpaper")).map(|w| w.0);
        Look {
            theme,
            pet: PETS.iter().find(|p| p.0 == text("pet")),
            effects: EFFECTS.iter().find(|e| e.0 == text("effects")).map_or("auto", |e| e.0),
            wall: chosen.unwrap_or(if theme == PLAIN { GLOW } else { "scene" }),
            follows: chosen.is_none(),
            sharp: saved.at("sharp").truthy(),
        }
    }

    /// Somebody wants everything drawn by the graphics card and gives it the memory.
    pub fn wants_graphics(&self) -> bool {
        self.effects == "full"
    }

    /// For the `html` element.
    pub fn attributes(&self) -> String {
        format!(r#" data-look="{}" data-effects="{}""#, self.theme, self.effects)
    }

    /// What is behind a page. `front` is a page to look at, where a picture stays sharp;
    /// behind text it is a small, soft copy, which costs next to nothing to draw. The picture is
    /// `private`: somebody who has not signed in sees the drawing of the theme.
    pub fn scene(&self, front: bool, private: bool) -> String {
        if self.wall == "none" {
            return String::new();
        }
        if self.wall == GLOW {
            return r#"<div class="scene glow" aria-hidden="true"></div>"#.into();
        }
        let picture = Some(()).filter(|_| self.wall == "own" && private).and_then(|()| crate::api::wallpaper::version());
        match picture {
            Some(v) => {
                let (class, part) = if front || self.sharp { ("photo", "") } else { ("photo soft", "part=soft&amp;") };
                format!(r#"<div class="scene {class}" aria-hidden="true"><img src="/api/wallpaper?{part}v={v}" alt=""></div>"#)
            }
            None => format!(r#"<div class="scene" aria-hidden="true">{SCENE}</div>"#),
        }
    }

    /// It walks along the bottom of the window.
    pub fn pet(&self) -> String {
        self.pet.map_or_else(String::new, |(id, _, drawing)| format!(r#"<div class="pet" data-pet="{id}" aria-hidden="true">{drawing}</div>"#))
    }

    /// The dialog for all of it. Works as a plain form; `ui/js/look.js` applies a choice at once.
    pub fn dialog(&self, mode: &str) -> String {
        let choice = |name: &str, id: &str, on: bool, class: &str, body: &str| {
            format!(r#"<label class="{class}"><input type="radio" name="{name}" value="{id}"{}>{body}</label>"#, if on { " checked" } else { "" })
        };
        let group = |title: &str, class: &str, body: &str| format!(r#"<fieldset><legend>{title}</legend><div class="{class}">{body}</div></fieldset>"#);
        let modes: String = [("light", "light_mode", "Light"), ("dark", "dark_mode", "Dark"), ("system", "contrast", "System")]
            .iter()
            .map(|(id, icon, label)| choice("mode", id, *id == mode, "seg", &format!("<span>{}{label}</span>", kit::symbol(icon, ""))))
            .collect();
        let themes: String = THEMES
            .iter()
            .map(|(id, label)| choice("theme", id, *id == self.theme, "swatch", &format!(r#"<i data-look="{id}"></i><span>{label}</span>"#)))
            .collect();
        let version = crate::api::wallpaper::version();
        let own = self.wall == "own" && version.is_some();
        let picture = version.map_or_else(String::new, |v| format!(r#"<img src="/api/wallpaper?part=soft&amp;v={v}" alt="">"#));
        let mut walls: String = WALLS
            .iter()
            .map(|(id, label)| {
                let inside = match *id {
                    "none" | GLOW => String::new(),
                    "scene" => SCENE.to_owned(),
                    _ => picture.clone(),
                };
                let on = if *id == "own" { own } else { *id == self.wall || (*id == "scene" && self.wall == "own" && !own) };
                let html = choice("wallpaper", id, on, &format!("wall wall-{id}"), &format!(r#"<i class="mini">{inside}</i><span>{label}</span>"#));
                if *id == "own" && version.is_none() { html.replacen("<label ", "<label hidden ", 1) } else { html }
            })
            .collect();
        walls += &format!(
            r#"<label class="wall upload" data-upload hidden><input type="file" accept="image/*"><i class="mini">{}</i><span>Choose a picture</span></label>"#,
            kit::symbol("upload", "")
        );
        let sharp = format!(
            r#"<label class="look-check"{}><input type="checkbox" name="sharp"{}><span>Keep the picture sharp behind text too</span></label>"#,
            if own { "" } else { " hidden" },
            if self.sharp { " checked" } else { "" }
        );
        let none = format!(r#"<i class="mini">{}</i><span>No pet</span>"#, kit::symbol("close", ""));
        let pets: String = choice("pet", "none", self.pet.is_none(), "wall", &none) + &PETS
            .iter()
            .map(|(id, label, _)| choice("pet", id, self.pet.is_some_and(|p| p.0 == *id), "wall", &format!(r#"<i class="mini"><img src="/ui/pets/{id}.svg" alt=""></i><span>{label}</span>"#)))
            .collect::<String>();
        let effects: String = EFFECTS
            .iter()
            .map(|(id, label, hint)| choice("effects", id, *id == self.effects, "effect", &format!("<b>{label}</b><span>{hint}</span>")))
            .collect();
        format!(
            r#"<form method="post" class="look" data-native data-look-form{}><input type="hidden" name="action" value="look">{}{}{}{}{}<noscript><button type="submit">Save</button></noscript></form>"#,
            if self.follows { " data-follows" } else { "" },
            group("Brightness", "segs", &modes),
            group("Colours", "swatches", &themes),
            group("Wallpaper", "walls", &walls).replacen("</fieldset>", &format!("{sharp}</fieldset>"), 1),
            group("Pet", "walls pets", &pets),
            group("Effects", "effects", &effects),
        )
    }
}

/// The form of [`Look::dialog`], from any page. A field that is missing stays as it is.
pub(super) async fn submit(c: &Context, fields: &Form) -> Result<Response> {
    let f = |key: &str| fields.get(key).map(String::as_str);
    let mut look = c.get("/api/settings").await?.at("appearance").clone();
    if !look.is_object() {
        look = json!({});
    }
    let mut set = |key: &str, known: &dyn Fn(&str) -> bool| match f(key) {
        None => Ok(()),
        Some(value) if known(value) => {
            look.set(key, value);
            Ok(())
        }
        Some(_) => Err("Invalid setting".to_owned()),
    };
    set("theme", &|v| THEMES.iter().any(|t| t.0 == v))?;
    set("pet", &|v| v == "none" || PETS.iter().any(|p| p.0 == v))?;
    set("effects", &|v| EFFECTS.iter().any(|e| e.0 == v))?;
    set("wallpaper", &|v| WALLS.iter().any(|w| w.0 == v))?;
    if f("wallpaper").is_some() {
        look.set("sharp", f("sharp").is_some());
    }
    c.json("PATCH", "/api/settings", json!({"appearance": look})).await?;
    let mut res = Redirect::to(&c.path).into_response();
    if let Some(mode) = f("mode").filter(|m| matches!(*m, "light" | "dark" | "system")) {
        c.remember_mode(&mut res, mode);
    }
    Ok(res)
}

#[test]
fn only_known_names_reach_the_page() {
    let css = include_str!("../../ui/css/00-tokens.css");
    for (id, _) in THEMES {
        assert!(id == PLAIN || css.contains(&format!("[data-look={id}]")), "{id} has no colours");
    }
    let look = Look::load();
    assert!(!look.wants_graphics() && look.theme == PLAIN && look.pet().is_empty(), "nothing is chosen for anybody");
    assert_eq!(look.scene(true, true), r#"<div class="scene glow" aria-hidden="true"></div>"#, "light glass is the look to start with");
    for (id, _, svg) in PETS {
        for part in ["pet-body", "pet-eyes", "pet-foot"] {
            assert!(svg.contains(part), "{id} has no {part}");
        }
        assert!(!svg.contains("<script") && !svg.contains(" on"), "{id}");
    }
}
