use serde::Deserialize;
use std::collections::BTreeMap;

#[derive(Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct Options {
    pub component: String,
    pub body: String,
    pub local: bool,
    pub combine: bool,
    pub snaps: bool,
    pub tolerance: f64,
    pub edge_angle: f64,
    pub signature: String,
    pub color: String,
}

impl Default for Options {
    fn default() -> Self {
        Self {
            component: String::new(),
            body: String::new(),
            local: false,
            combine: false,
            snaps: true,
            tolerance: 0.05,
            edge_angle: 30.0,
            signature: "SprutCAM".into(),
            color: "#B8BFC9".into(),
        }
    }
}

impl Options {
    pub fn rgb(&self) -> Result<[f32; 3], String> {
        let hex = self.color.strip_prefix('#').unwrap_or(&self.color);
        if hex.len() != 6 || !hex.bytes().all(|c| c.is_ascii_hexdigit()) {
            return Err("Укажите цвет в формате #RRGGBB.".into());
        }
        let n = u32::from_str_radix(hex, 16).map_err(|e| e.to_string())?;
        Ok([16, 8, 0].map(|shift| ((n >> shift) & 255u32) as f32 / 255.0))
    }

    pub fn validate(&self) -> Result<(), String> {
        if !(0.001..=1000.0).contains(&self.tolerance) {
            return Err("Допуск триангуляции должен быть от 0,001 до 1000 мм.".into());
        }
        if !(0.0..=180.0).contains(&self.edge_angle) {
            return Err("Угол выделения рёбер должен быть от 0 до 180°.".into());
        }
        if !matches!(self.signature.as_str(), "SprutCAM" | "The CAM") {
            return Err("Выберите подпись SprutCAM или The CAM.".into());
        }
        Ok(())
    }
}

// Both the compact component.list response and our transforms are column-major.
pub type Matrix = [[f64; 4]; 4];
const IDENTITY: Matrix = [
    [1., 0., 0., 0.],
    [0., 1., 0., 0.],
    [0., 0., 1., 0.],
    [0., 0., 0., 1.],
];

fn product(parent: Matrix, child: Matrix) -> Matrix {
    child.map(|column| std::array::from_fn(|r| (0..4).map(|k| parent[k][r] * column[k]).sum()))
}

pub fn place(m: &Matrix, [x, y, z]: [f64; 3]) -> [f64; 3] {
    std::array::from_fn(|r| m[0][r] * x + m[1][r] * y + m[2][r] * z + m[3][r])
}

#[derive(Deserialize)]
pub struct Scene {
    components: Vec<Component>,
    pending_moves: Vec<serde_json::Value>,
}

#[derive(Deserialize)]
struct Component {
    id: u64,
    name: String,
    bodies: Vec<String>,
    occurrences: Vec<Occurrence>,
}

#[derive(Deserialize)]
struct Occurrence {
    parent: u64,
    transform: Option<Matrix>,
}

pub struct BodyPlan<'a> {
    pub owner: u64,
    pub name: &'a str,
    pub placements: Vec<Placement<'a>>,
}

pub struct Placement<'a> {
    pub matrix: Matrix,
    pub instance: usize,
    pub source_file: Option<&'a str>,
}

impl Scene {
    // model.faces and model.edges report the first occurrence in world space,
    // including when the export filter requests component-local coordinates.
    pub fn first_world(&self, mut owner: u64) -> Option<Matrix> {
        let mut world = IDENTITY;
        for _ in 0..self.components.len() {
            if owner == 0 {
                return Some(world);
            }
            let component = self.components.iter().find(|c| c.id == owner)?;
            let first = component.occurrences.first()?;
            world = product(first.transform.unwrap_or(IDENTITY), world);
            owner = first.parent;
        }
        None
    }

    // Visit each occurrence path. A reused component needs just one model.mesh call per
    // body, but the result is placed once for every path from the assembly root.
    pub fn plan(&self, options: &Options) -> Result<Vec<BodyPlan<'_>>, String> {
        options.validate()?;
        if !self.pending_moves.is_empty() {
            return Err("Сначала зафиксируйте или отмените незавершённое перемещение.".into());
        }
        let mut children = BTreeMap::<u64, Vec<(&Component, Matrix)>>::new();
        let mut owners = BTreeMap::new();
        let mut selected = None;
        let mut root = None;
        for c in &self.components {
            if c.id == 0 {
                root = Some(c);
            }
            // STEP imports can give both the document root and the part the file stem.
            // The empty filter already selects the root.
            if c.id != 0 && !options.component.is_empty() && c.name == options.component {
                if selected.is_some() {
                    return Err(format!("Имя компонента «{}» неоднозначно.", c.name));
                }
                selected = Some(c);
            }
            for b in &c.bodies {
                if owners.insert(b, c).is_some() {
                    return Err(format!(
                        "Переименуйте одно из тел «{b}». Имена должны различаться."
                    ));
                }
            }
            for instance in &c.occurrences {
                children
                    .entry(instance.parent)
                    .or_default()
                    .push((c, instance.transform.unwrap_or(IDENTITY)));
            }
        }
        if !options.component.is_empty() && selected.is_none() {
            return Err(format!(
                "Нет компонента «{}». Укажите имя без номера экземпляра.",
                options.component
            ));
        }
        if !options.body.is_empty() {
            let owner = owners
                .get(&options.body)
                .ok_or_else(|| format!("Нет исходного тела «{}».", options.body))?;
            if options.local && selected.is_none() {
                selected = Some(*owner);
            }
        }
        let root = root.ok_or("В сборке отсутствует корневой компонент.")?;
        let start = if options.local {
            selected.unwrap_or(root)
        } else {
            root
        };
        let mut stack = vec![(start, IDENTITY, selected.is_none(), 0usize)];
        let mut plan = BTreeMap::new();
        let mut visits = 0;
        while let Some((c, matrix, in_scope, depth)) = stack.pop() {
            visits += 1;
            if depth >= self.components.len() || visits > 100_000 {
                return Err(
                    "Слишком много размещений или обнаружен цикл в структуре сборки.".into(),
                );
            }
            let include = in_scope || selected.is_some_and(|s| s.id == c.id);
            if include {
                for name in &c.bodies {
                    if options.body.is_empty() || name == &options.body {
                        let item = plan.entry(name).or_insert_with(|| BodyPlan {
                            owner: c.id,
                            name,
                            placements: Vec::new(),
                        });
                        item.placements.push(Placement {
                            matrix,
                            instance: visits,
                            source_file: (c.id != 0 && osd_stem(&c.name).is_some())
                                .then_some(c.name.as_str()),
                        });
                    }
                }
            }
            if let Some(list) = children.get(&c.id) {
                for &(child, local) in list.iter().rev() {
                    stack.push((child, product(matrix, local), include, depth + 1));
                }
            }
        }
        if plan.is_empty() {
            return Err("В выбранной части модели нет тел для экспорта.".into());
        }
        Ok(plan.into_values().collect())
    }
}

pub fn osd_stem(name: &str) -> Option<&str> {
    let (stem, extension) = name.rsplit_once('.')?;
    (!stem.is_empty() && extension.eq_ignore_ascii_case("osd")).then_some(stem)
}

pub fn validate_single(plan: &[BodyPlan<'_>], combine: bool) -> Result<(), String> {
    let mut placements = plan.iter().flat_map(|body| &body.placements);
    let Some(first) = placements.next() else {
        return Ok(());
    };
    if combine
        || placements.all(|other| first.source_file.is_some() && other.instance == first.instance)
    {
        return Ok(());
    }
    Err("Для отдельных тел или размещений выберите «Набор OSD» либо явно разрешите объединение в один OSD.".into())
}

#[cfg(test)]
mod tests {
    use super::*;
    fn scene() -> Scene {
        serde_json::from_str(r#"{"pending_moves":[],"components":[
          {"id":0,"name":"root","bodies":["base"],"occurrences":[]},
          {"id":1,"name":"A","bodies":[],"occurrences":[{"parent":0,"transform":[[0,1,0,0],[-1,0,0,0],[0,0,1,0],[10,20,30,1]]},{"parent":0}]},
          {"id":2,"name":"B","bodies":["body"],"occurrences":[{"parent":1,"transform":[[1,0,0,0],[0,1,0,0],[0,0,1,0],[3,4,0,1]]}]}
        ]}"#).unwrap()
    }

    #[test]
    fn fill_color() {
        let mut opt = Options::default();
        assert_eq!(opt.rgb().unwrap(), [184., 191., 201.].map(|c| c / 255.));
        opt.color = "abcdef".into();
        assert!(opt.rgb().is_ok());
        opt.color = "я0000".into();
        assert!(opt.rgb().is_err());
    }

    #[test]
    fn nested_and_repeated() {
        let scene = scene();
        assert_eq!(
            place(&scene.first_world(2).unwrap(), [0.; 3]),
            [6., 23., 30.]
        );
        let plan = scene.plan(&Options::default()).unwrap();
        assert_eq!(plan.len(), 2);
        let b = &plan[1];
        assert_eq!((b.name, b.owner), ("body", 2));
        let points: Vec<_> = b
            .placements
            .iter()
            .map(|p| place(&p.matrix, [1., 2., 3.]))
            .collect();
        assert_eq!(points, [[4., 24., 33.], [4., 6., 3.]]);
    }

    #[test]
    fn single_export_requires_one_body_or_one_source_occurrence() {
        let scene: Scene = serde_json::from_str(r#"{"pending_moves":[],"components":[
          {"id":0,"name":"root.osd","bodies":["root A","root B"],"occurrences":[]},
          {"id":1,"name":"0002_Опора.OSD","bodies":["part A","part B"],"occurrences":[{"parent":0},{"parent":0}]}
        ]}"#).unwrap();
        let mut options = Options::default();
        let plan = scene.plan(&options).unwrap();
        assert!(
            validate_single(&plan, false)
                .unwrap_err()
                .contains("Набор OSD")
        );
        assert!(validate_single(&plan, true).is_ok());

        options.local = true;
        options.component = "0002_Опора.OSD".into();
        assert!(validate_single(&scene.plan(&options).unwrap(), false).is_ok());
        options.local = false;
        assert!(validate_single(&scene.plan(&options).unwrap(), false).is_err());

        options.component.clear();
        options.body = "root A".into();
        assert!(validate_single(&scene.plan(&options).unwrap(), false).is_ok());
    }

    #[test]
    fn subtree_origin_and_missing_names() {
        let scene = scene();
        let mut opts = Options {
            local: true,
            body: "body".into(),
            ..Default::default()
        };
        let test = |opts: &Options, point| {
            let plan = scene.plan(opts).unwrap();
            assert_eq!(plan[0].placements.len(), 1);
            assert_eq!(place(&plan[0].placements[0].matrix, [0.; 3]), point);
        };
        test(&opts, [0.; 3]);
        opts.component = "A".into();
        test(&opts, [3., 4., 0.]);
        opts.body = "base".into();
        assert!(scene.plan(&opts).is_err());
        opts.component = "missing".into();
        assert!(scene.plan(&opts).is_err());
    }
}
