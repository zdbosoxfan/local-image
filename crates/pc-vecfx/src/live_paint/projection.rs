//! Display/export projection of the live-paint group variant. It fails explicitly rather
//! than guessing, and never stores paint in names, caches, a global map or another live-group variant.
use super::{Graph, LivePaintSpec, Result, error, validate_spec};
use photocraft_doc::vector_design::live::LiveGroup;
use photocraft_doc::{Document, Layer, LayerContent, LayerId};

pub fn read_spec(layer: &Layer) -> Result<Option<LivePaintSpec>> {
    let Some(LiveGroup::LivePaint(spec)) = &layer.vector.live else { return Ok(None) };
    validate_spec(spec)?;
    Ok(Some(spec.clone()))
}
pub fn write_spec(layer: &mut Layer, spec: &LivePaintSpec) -> Result<()> {
    validate_spec(spec)?;
    layer.vector.live = Some(LiveGroup::LivePaint(spec.clone()));
    Ok(())
}
pub fn project_document(source: &Document) -> Result<Document> {
    let mut out = source.clone();
    let mut next = crate::blend::max_document_id(source);
    let mut count = 0usize;
    fn walk(layers: &mut [Layer], depth: usize, next: &mut u64, count: &mut usize) -> Result<()> {
        if depth > 16 {
            return Err(error("live paint hierarchy exceeds depth budget"));
        }
        for layer in layers {
            *count += 1;
            if *count > 16384 {
                return Err(error("live paint projection layer budget exceeded"));
            }
            if let Some(spec) = read_spec(layer)? {
                let LayerContent::Group(group) = &mut layer.content else { return Err(error("live paint metadata requires a group")) };
                group.children = Graph::new(&group.children, spec.gap)?.expand(&group.children, &spec)?;
                layer.vector.live = None;
            }
            if layer.id.0 == 0 {
                *next = next.checked_add(1).ok_or_else(|| error("projection ID overflow"))?;
                layer.id = LayerId(*next);
            }
            if let Some(children) = layer.children_mut() {
                walk(children, depth + 1, next, count)?;
            }
        }
        Ok(())
    }
    walk(&mut out.layers, 0, &mut next, &mut count)?;
    crate::blend::prepare_caches(&mut out).map_err(error)?;
    Ok(out)
}
