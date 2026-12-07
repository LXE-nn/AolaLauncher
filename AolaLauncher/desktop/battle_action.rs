use crate::avm2::{Object, TObject, Value, property::Property};
use crate::context::RenderContext;
use crate::display_object::{DisplayObject, TDisplayObject};
use crate::string::AvmString;

fn slot<'gc>(object: Object<'gc>, name: &str) -> Option<Value<'gc>> {
    let (_, _, property) = object.vtable().resolved_traits().iter().find(|(local, _, _)| {
        local.to_utf8_lossy() == name
    })?;
    let Property::Slot { slot_id } = *property else {
        return None;
    };
    Some(object.get_slot(slot_id))
}

pub(crate) fn render_standing_pose<'gc>(
    action: DisplayObject<'gc>,
    context: &mut RenderContext<'_, 'gc>,
) -> bool {
    let standing_pose = || {
        action.as_movie_clip()?;
        let parent = action.parent()?.object2()?;
        let name = parent.instance_class().name();
        if name.local_name().to_utf8_lossy() != "MCPetContainer"
            || name.namespace().as_uri_opt()?.to_utf8_lossy() != "mmo.petfightnew.common"
            || !context.stage.root_clip()?.movie().url().starts_with("https://aola.100bt.com/play/")
        {
            return None;
        }
        let parent = Object::from(parent);
        if !matches!(slot(parent, "_isAttack"), Some(Value::Bool(true))) {
            return None;
        }
        let Some(Value::Integer(frame @ (3..=6 | 9..=11))) = slot(parent, "_currentFrame") else {
            return None;
        };
        let current = slot(parent, "_currentActionMovie")?.as_object()?.as_display_object()?;
        if current.as_ptr() != action.as_ptr() {
            return None;
        }
        let strategy = slot(parent, "_movieStrategy")?.as_object()?;
        let cache = slot(strategy, "_movieCache")?.as_object()?;
        // The game's action cache uses key 1 for the same actor's standing pose.
        let standing = cache.get_dynamic_property(AvmString::new_utf8(context.gc_context, "1"))?
            .as_object()?.as_display_object()?;
        if standing.parent().is_some() || standing.as_ptr() == action.as_ptr() {
            return None;
        }
        standing.as_movie_clip()?;
        Some((standing, frame))
    };
    let Some((standing, frame)) = standing_pose() else {
        return false;
    };
    let before = context.commands.commands.len();
    standing.render(context);
    let drawn = context.commands.commands.len() > before;
    if drawn {
        crate::battle_visuals::observe_standing_pose(frame);
    }
    drawn
}
