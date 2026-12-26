use rowan::{GreenNode, GreenNodeBuilder, NodeCache};

use crate::{
    LuaParseEvent,
    parser::{EventOrder, MarkEvent},
};

#[derive(Debug)]
pub struct LuaTreeBuilder<'a> {
    text: &'a str,
    events: Vec<MarkEvent>,
    order: EventOrder,
    node_cache: Option<&'a mut NodeCache>,
}

impl<'a> LuaTreeBuilder<'a> {
    pub fn new(
        text: &'a str,
        events: Vec<MarkEvent>,
        node_cache: Option<&'a mut NodeCache>,
    ) -> Self {
        Self {
            text,
            events,
            order: EventOrder::default(),
            node_cache,
        }
    }

    pub fn build(&mut self) {
        self.order = EventOrder::new(&self.events);
    }

    pub fn finish(self) -> GreenNode {
        let mut builder = match self.node_cache {
            Some(cache) => GreenNodeBuilder::with_cache(cache),
            None => GreenNodeBuilder::new(),
        };
        self.order.emit(&self.events, |event| match event {
            LuaParseEvent::StartNode(kind) => builder.start_node(kind.into()),
            LuaParseEvent::Token(kind, range) => {
                let text = &self.text[range.start_offset..range.end_offset()];
                builder.token(kind.into(), text);
            }
            LuaParseEvent::FinishNode => builder.finish_node(),
        });
        builder.finish()
    }
}
