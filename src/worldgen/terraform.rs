//! Terraforming of a generated terrestrial World: Vanilla
//! `WorldLayout::addBiomeRegion` / `expandBiomeRegion` /
//! `setLayerEnvironmentBiome`, their previews, and
//! `WorldTemplate::blockBiomeInfo`, which `WorldGenerator::reapplyBiome`
//! compares live tiles against.
//!
//! The layout is rebuilt from the World's generation profile (generation is
//! deterministic) and the stored list of terraform edits is replayed on it,
//! so the World keeps no second copy of the layout.

use super::*;

/// One layout change, stored with the World in the order it happened.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "camelCase")]
pub enum TerraformEdit {
    #[serde(rename_all = "camelCase")]
    AddBiome { position: [i32; 2], biome: String, sub_block_selector: String, width: i32 },
    #[serde(rename_all = "camelCase")]
    ExpandBiome { position: [i32; 2], width: i32 },
    #[serde(rename_all = "camelCase")]
    LayerEnvironment { position: [i32; 2] },
}

/// `WorldTemplate::BlockInfo` as `blockBiomeInfo` fills it (no caves).
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct BiomeBlockInfo {
    pub block_biome: u8,
    pub environment_biome: u8,
    pub biome_transition: bool,
    pub foreground: u16,
    pub background: u16,
}

/// The live layout of a terrestrial World.
pub struct TerraformLayout {
    plan: TerrestrialWorldPlan,
}

impl TerraformLayout {
    /// The layout `manifest` was generated with, with its terraform edits
    /// applied. None for Worlds without a terrestrial layout.
    pub fn rebuild(manifest: &WorldGenerationManifest, root: &Arc<RustRoot>) -> Result<Option<Self>> {
        if manifest.terrestrial_type.is_empty() || manifest.terrestrial_type == "asteroids" || manifest.planet_size.is_empty() {
            return Ok(None);
        }
        let profile = PlanetBootstrapProfile {
            format_version: 1,
            display_name: manifest.display_name.clone(),
            world_id: manifest.world_id.clone(),
            coordinate: manifest.coordinate,
            system_name: manifest.system_name.clone(),
            terrestrial_type: manifest.terrestrial_type.clone(),
            planet_size: manifest.planet_size.clone(),
            seed: manifest.seeds.root,
            export_manifest: String::new(),
        };
        // The planet's own parameters: other mods may be installed by now.
        let mut plan = TerrestrialWorldPlan::build_stored(profile, &manifest.client_world_parameters, root)?;
        // Instance Worlds override the threat level after generation.
        if let Some(level) = manifest.client_world_parameters.get("threatLevel").and_then(JsonValue::as_f64) {
            plan.threat_level = level as f32;
        }
        let mut layout = Self { plan };
        for edit in &manifest.terraform_edits {
            layout.apply(edit, root)?;
        }
        Ok(Some(layout))
    }

    pub fn world_width(&self) -> i32 { self.plan.definition.world_size[0] as i32 }

    /// `WorldTemplate::previewAddBiomeRegion` / `previewExpandBiomeRegion`:
    /// the tile rects (x may leave the World; padded by the blend size) the
    /// edit would change. Empty when it changes nothing.
    pub fn preview(&self, edit: &TerraformEdit) -> Vec<[i32; 4]> {
        let rects = match edit {
            TerraformEdit::AddBiome { position, width, .. } => {
                let Some((layer_index, cell)) = self.find_layer_and_cell(*position) else { return Vec::new() };
                let mut layer = LayerCells::of(&self.plan.layers[layer_index]);
                let target = layer.cells[cell].clone();
                // A placeholder region stands in for the new one.
                let dummy = Arc::new((*target).clone());
                layer.split_at(cell, position[0], target, dummy);
                self.expand_in_layer(layer_index, layer, cell + 1, *width).1
            }
            TerraformEdit::ExpandBiome { position, width } => {
                let Some((layer_index, cell)) = self.find_layer_and_cell(*position) else { return Vec::new() };
                self.expand_in_layer(layer_index, LayerCells::of(&self.plan.layers[layer_index]), cell, *width).1
            }
            TerraformEdit::LayerEnvironment { .. } => Vec::new(),
        };
        let pad = self.plan.region_blending.ceil() as i32;
        rects.into_iter().map(|[x0, y0, x1, y1]| [x0 - pad, y0 - pad, x1 + pad, y1 + pad]).collect()
    }

    /// Apply one edit (WorldLayout::addBiomeRegion / expandBiomeRegion /
    /// setLayerEnvironmentBiome).
    pub fn apply(&mut self, edit: &TerraformEdit, root: &Arc<RustRoot>) -> Result<()> {
        let width_limit = self.world_width();
        match edit {
            TerraformEdit::AddBiome { position, biome, sub_block_selector, width } => {
                let Some((layer_index, cell)) = self.find_layer_and_cell(*position) else { return Ok(()) };
                let region = self.new_biome_region(layer_index, cell, biome, sub_block_selector, root)?;
                let mut layer = LayerCells::of(&self.plan.layers[layer_index]);
                let target = layer.cells[cell].clone();
                layer.split_at(cell, position[0], target, Arc::new(region));
                let (layer, _) = self.expand_in_layer(layer_index, layer, cell + 1, (*width).min(width_limit));
                layer.store(&mut self.plan.layers[layer_index]);
            }
            TerraformEdit::ExpandBiome { position, width } => {
                let Some((layer_index, cell)) = self.find_layer_and_cell(*position) else { return Ok(()) };
                let (layer, _) = self.expand_in_layer(layer_index, LayerCells::of(&self.plan.layers[layer_index]), cell, (*width).min(width_limit));
                layer.store(&mut self.plan.layers[layer_index]);
            }
            TerraformEdit::LayerEnvironment { position } => {
                let Some((layer_index, cell)) = self.find_layer_and_cell(*position) else { return Ok(()) };
                let layer = &mut self.plan.layers[layer_index];
                let biome_index = layer.cells[cell].biome_index;
                // Vanilla changes the shared regions in place, so every cell
                // of the layer that shares one sees the change.
                let mut changed: Vec<(*const RegionPlan, Arc<RegionPlan>)> = Vec::new();
                for slot in layer.cells.iter_mut() {
                    let key = Arc::as_ptr(slot);
                    if let Some((_, replacement)) = changed.iter().find(|(old, _)| *old == key) {
                        *slot = replacement.clone();
                        continue;
                    }
                    let mut region = (**slot).clone();
                    region.environment_biome_index = biome_index;
                    let replacement = Arc::new(region);
                    changed.push((key, replacement.clone()));
                    *slot = replacement;
                }
            }
        }
        self.refresh_region_data()
    }

    /// The base name of the block biome of the cell at `position`
    /// (what setLayerEnvironmentBiome returns).
    pub fn biome_name_at(&self, position: [i32; 2]) -> Option<String> {
        let (layer, cell) = self.find_layer_and_cell(position)?;
        Some(self.plan.layers[layer].cells[cell].biome.name.to_string())
    }

    /// WorldLayout::toJson after the edits (the WorldStart `regionData`).
    pub fn region_data(&self) -> &JsonValue { &self.plan.region_data }

    /// WorldLayout::getBiome (1-based; 0 is no biome).
    pub fn biome(&self, index: u8) -> Option<&Arc<BiomeDefinition>> {
        index.checked_sub(1).and_then(|i| self.plan.layout_registry.biomes.get(i as usize))
    }

    /// Every registered biome with its index (plant distribution recipes).
    pub fn biomes(&self) -> impl Iterator<Item = (u8, &Arc<BiomeDefinition>)> {
        self.plan.layout_registry.biomes.iter().enumerate().map(|(i, b)| ((i + 1) as u8, b))
    }

    /// WorldTemplate::blockBiomeInfo(x, y).
    pub fn block_biome_info(&self, x: i32, y: i32) -> BiomeBlockInfo {
        let plan = &self.plan;
        let mut info = BiomeBlockInfo { block_biome: 0, environment_biome: 0, biome_transition: false, foreground: EMPTY_MATERIAL_ID, background: EMPTY_MATERIAL_ID };
        let flat = plan.weightings(x, y);
        let blend_noise_offset = plan.blend_noise.as_ref().map(|noise| noise.get2(x as f32, y as f32) as i32).unwrap_or(0);
        let (block_pos, block, transition) = match plan.block_noise.as_ref() {
            Some(noise) => {
                let p = noise.apply([x, y], plan.definition.world_size);
                (p, plan.weightings(p[0] + blend_noise_offset, p[1]), plan.weightings(p[0], p[1]))
            }
            None => ([x, y], flat.clone(), flat.clone()),
        };
        let (Some(primary_flat), Some(primary_block)) = (flat.first(), block.first()) else { return info };
        info.block_biome = primary_block.region.biome_index;
        info.environment_biome = primary_flat.region.environment_biome_index;
        info.biome_transition = transition.first().map_or(false, |w| w.weight < plan.biome_transition_threshold);
        let biome = &primary_block.region.biome;
        info.foreground = biome.main_block;
        info.background = biome.main_block;
        for (index, selector) in primary_block.region.sub_blocks.iter().enumerate() {
            if selector.sample(primary_block.x_value - blend_noise_offset, block_pos[1]) > 0.0 {
                if let Some(material) = biome.sub_blocks.get(index).copied() {
                    info.foreground = material;
                    info.background = material;
                }
                break;
            }
        }
        info
    }

    /// WorldLayout::findLayerAndCell: the last layer starting below y, and
    /// the cell containing x.
    fn find_layer_and_cell(&self, position: [i32; 2]) -> Option<(usize, usize)> {
        let layers = &self.plan.layers;
        let mut found = None;
        for (index, layer) in layers.iter().enumerate() {
            if layer.minimum_height < position[1] { found = Some(index) } else { break }
        }
        let index = found?;
        let layer = &layers[index];
        if layer.cells.is_empty() { return None; }
        let x = position[0].rem_euclid(self.world_width());
        Some((index, layer.boundaries.partition_point(|b| *b < x).min(layer.cells.len() - 1)))
    }

    /// The region WorldLayout::addBiomeRegion builds: the target region's
    /// terrain, caves, ores and liquids with the new biome and new sub-block
    /// selectors.
    fn new_biome_region(&mut self, layer_index: usize, cell: usize, biome_name: &str, sub_block_selector: &str, root: &Arc<RustRoot>) -> Result<RegionPlan> {
        let databases = root.worldgen();
        let layer = &self.plan.layers[layer_index];
        let target = layer.cells[cell].clone();
        let base_height = layer.base_height;
        let seed = self.plan.profile.seed;
        let mut biome = databases.biomes().resolve(
            biome_name,
            random::static_u64(&[StaticPart::U64(seed), StaticPart::Str("BiomeSeed")]),
            base_height as f32,
            self.plan.threat_level,
            root.gameplay(),
            databases.functions(),
            root.assets(),
            root.entities().plants(),
        )?;
        biome.ores = target.biome.ores.clone();
        let factory = TerrainSelectorFactory::new(databases.terrain());
        let parameters = TerrainSelectorParameters { world_width: self.plan.definition.world_size[0], base_height: base_height as f32, seed: 0, commonality: 1.0 };
        let mut region = (*target).clone();
        region.sub_blocks = Vec::with_capacity(biome.sub_blocks.len());
        region.sub_block_selector_indexes = Vec::with_capacity(biome.sub_blocks.len());
        region.sub_block_name = sub_block_selector.to_owned();
        for index in 0..biome.sub_blocks.len() {
            let selector = factory.compile_named(sub_block_selector, TerrainSelectorParameters {
                seed: random::static_u64(&[StaticPart::U64(seed), StaticPart::U64(index as u64), StaticPart::Str("subBlocks")]),
                ..parameters
            })?;
            region.sub_block_selector_indexes.push(self.plan.layout_registry.register_selector(&selector)?);
            region.sub_blocks.push(selector);
        }
        let biome = Arc::new(biome);
        region.biome_index = self.plan.layout_registry.register_biome(biome.clone())?;
        region.biome = biome;
        Ok(region)
    }

    /// WorldLayout::expandRegionInLayer: grow the region of `cell_index` to
    /// `new_width`, centred on itself; returns the layer and the rects newly
    /// covered (unchanged layer and no rects when it can't grow).
    fn expand_in_layer(&self, layer_index: usize, mut layer: LayerCells, cell_index: usize, new_width: i32) -> (LayerCells, Vec<[i32; 4]>) {
        let width = self.world_width();
        let mut rects = Vec::new();
        if layer.cells.len() == 1 {
            tracing::info!("Cannot expand region as it already fills the layer");
            return (layer, rects);
        }
        let y_start = self.plan.layers[layer_index].minimum_height;
        let layer_top = self.plan.layers.get(layer_index + 1).map_or(self.plan.definition.world_size[1] as i32, |l| l.minimum_height);
        if new_width == width {
            layer.cells = vec![layer.cells[cell_index].clone()];
            layer.boundaries.clear();
            rects.push([0, y_start, width, layer_top]);
            return (layer, rects);
        }

        struct Cell { l: i32, r: i32, region: Arc<RegionPlan> }
        let target = layer.cells[cell_index].clone();
        let last = layer.cells.len() - 1;
        let (mut targets, mut others) = (Vec::<Cell>::new(), Vec::<Cell>::new());
        let mut left = 0;
        for i in 0..=last {
            let right = if i == last { width } else { layer.boundaries[i] };
            let same = Arc::ptr_eq(&layer.cells[i], &target);
            let cell = Cell { l: left, r: right, region: layer.cells[i].clone() };
            if i == cell_index || (i == 0 && cell_index == last && same) || (cell_index == 0 && i == last && same) {
                targets.push(cell);
            } else {
                others.push(cell);
            }
            left = right;
        }
        let current: i32 = targets.iter().map(|c| c.r - c.l).sum();
        if current >= new_width {
            tracing::info!("New cell width ({new_width}) must be greater than current cell width {current}!");
            return (layer, rects);
        }
        let expand_right = (0.5 * (new_width - current) as f64).ceil() as i32;
        let expand_left = (0.5 * (new_width - current) as f64).floor() as i32;
        let last_target = targets.len() - 1;
        rects.push([targets[0].r, y_start, targets[0].r + expand_right, layer_top]);
        rects.push([targets[last_target].l - expand_left, y_start, targets[last_target].l, layer_top]);
        targets[0].r += expand_right;
        targets[last_target].l -= expand_left;

        let mut wrapped = Vec::new();
        for c in targets {
            if c.l < 0 {
                wrapped.push(Cell { l: 0, r: c.r, region: c.region.clone() });
                wrapped.push(Cell { l: width + c.l, r: width, region: c.region });
            } else if c.r > width {
                wrapped.push(Cell { l: c.l, r: width, region: c.region.clone() });
                wrapped.push(Cell { l: 0, r: c.r - width, region: c.region });
            } else {
                wrapped.push(c);
            }
        }
        for t in &wrapped {
            let mut kept = Vec::new();
            for o in others {
                let r_inside = o.r <= t.r && o.r >= t.l;
                let l_inside = o.l <= t.r && o.l >= t.l;
                if r_inside && l_inside { continue; }
                if r_inside { kept.push(Cell { l: o.l, r: t.l, region: o.region }); }
                else if l_inside { kept.push(Cell { l: t.r, r: o.r, region: o.region }); }
                else { kept.push(o); }
            }
            others = kept;
        }
        others.extend(wrapped);
        // List::sort is std::sort: ties keep no defined order; rBounds are
        // distinct here.
        others.sort_by_key(|c| c.r);
        layer.cells = others.iter().map(|c| c.region.clone()).collect();
        layer.boundaries = others[..others.len() - 1].iter().map(|c| c.r).collect();
        (layer, rects)
    }

    fn refresh_region_data(&mut self) -> Result<()> {
        let plan = &mut self.plan;
        let start_regions = std::mem::take(&mut plan.player_start_search_regions);
        let data = build_region_data(plan.definition.world_size, &plan.layers, &plan.layout_registry,
            plan.region_blending, plan.block_noise.as_ref(), plan.blend_noise.as_ref(), &start_regions);
        plan.player_start_search_regions = start_regions;
        plan.region_data = data?;
        Ok(())
    }
}

/// A layer's boundaries and cells while an edit is worked out.
struct LayerCells { boundaries: Vec<i32>, cells: Vec<Arc<RegionPlan>> }

impl LayerCells {
    fn of(layer: &LayerPlan) -> Self { Self { boundaries: layer.boundaries.clone(), cells: layer.cells.clone() } }

    fn store(self, layer: &mut LayerPlan) {
        layer.boundaries = self.boundaries;
        layer.cells = self.cells;
    }

    /// Split cell `cell` at x: [left part of target][new][rest of target].
    fn split_at(&mut self, cell: usize, x: i32, target: Arc<RegionPlan>, new: Arc<RegionPlan>) {
        // Vanilla: an insert exactly at the world wrap moves to x = 1.
        let insert_x = if x > 0 { x } else { 1 };
        self.boundaries.insert(cell, insert_x);
        self.cells.insert(cell, new);
        self.boundaries.insert(cell, insert_x - 1);
        self.cells.insert(cell, target);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn edits_round_trip_as_json() {
        let edit = TerraformEdit::AddBiome { position: [10, 500], biome: "forest".into(), sub_block_selector: "largeClumps".into(), width: 40 };
        let json = serde_json::to_value(&edit).unwrap();
        assert_eq!(json["kind"], "addBiome");
        assert_eq!(json["subBlockSelector"], "largeClumps");
        assert_eq!(serde_json::from_value::<TerraformEdit>(json).unwrap(), edit);
    }
}
