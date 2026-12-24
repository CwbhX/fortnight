//! A scroll area that keeps the caret of the notes editor inside it in view.
//!
//! The notes editor grows with its text, so it's the page around it that
//! scrolls, and iced has no way for a widget to scroll what it is in. The
//! editor says that its caret moved ([`CaretMoved`], through
//! `Widget::operate`), and [`follow_caret`], around the scrollable, scrolls
//! just far enough to show it. This happens before the frame is drawn, and
//! only when the caret moves, so the page can still be scrolled away from it.

use iced::advanced::widget::operation::{Operation, Scrollable, scrollable::AbsoluteOffset};
use iced::advanced::widget::{Id, Tree, tree};
use iced::advanced::{Clipboard, Layout, Shell, Widget, layout, mouse, overlay, renderer};
use iced::{Element, Event, Length, Rectangle, Size, Vector, window};
use std::any::Any;

/// The space kept above and below the caret.
const MARGIN: f32 = 24.0;

/// Given to `Operation::custom` with the caret's bounds; `true` if it moved
/// since it was last followed.
#[derive(Debug, Default)]
pub struct CaretMoved(pub bool);

/// Scrolls `content`, a scrollable, to the caret inside it when that moves.
pub fn follow_caret<'a, M, T, R>(content: impl Into<Element<'a, M, T, R>>) -> Follow<'a, M, T, R> {
    Follow {
        content: content.into(),
        below: 0.0,
    }
}

pub struct Follow<'a, M, T, R> {
    content: Element<'a, M, T, R>,
    below: f32,
}

impl<M, T, R> Follow<'_, M, T, R> {
    /// Leaves this much of the height for what comes after it in a column,
    /// which would otherwise get none when the content is tall.
    pub fn leave_below(mut self, height: f32) -> Self {
        self.below = height;
        self
    }
}

/// Finds the scrollable's view and the caret, if it moved.
#[derive(Default)]
struct Find {
    view: Option<Rectangle>,
    caret: Option<Rectangle>,
}

impl Operation for Find {
    fn traverse(&mut self, operate: &mut dyn FnMut(&mut dyn Operation)) {
        operate(self);
    }

    fn scrollable(
        &mut self,
        _id: Option<&Id>,
        bounds: Rectangle,
        _content_bounds: Rectangle,
        translation: Vector,
        _state: &mut dyn Scrollable,
    ) {
        self.view.get_or_insert(bounds + translation);
    }

    fn custom(&mut self, _id: Option<&Id>, bounds: Rectangle, state: &mut dyn Any) {
        if let Some(moved) = state.downcast_mut::<CaretMoved>()
            && std::mem::take(&mut moved.0)
        {
            self.caret = Some(bounds);
        }
    }
}

impl Find {
    /// How far to scroll down (or up, below 0) to show the caret.
    fn distance(&self) -> Option<f32> {
        let (view, caret) = (self.view?, self.caret?);
        let above = caret.y - MARGIN - view.y;
        let below = caret.y + caret.height + MARGIN - (view.y + view.height);
        if above < 0.0 {
            Some(above)
        } else if below > 0.0 {
            // In a very low view, the top of the caret comes first.
            Some(below.min(above))
        } else {
            None
        }
    }
}

/// Scrolls the first scrollable by a distance.
struct ScrollBy(Option<f32>);

impl Operation for ScrollBy {
    // The scrollable comes first: there is no need to look inside it.
    fn traverse(&mut self, _operate: &mut dyn FnMut(&mut dyn Operation)) {}

    fn scrollable(
        &mut self,
        _id: Option<&Id>,
        bounds: Rectangle,
        content_bounds: Rectangle,
        _translation: Vector,
        state: &mut dyn Scrollable,
    ) {
        if let Some(y) = self.0.take() {
            state.scroll_by(AbsoluteOffset { x: 0.0, y }, bounds, content_bounds);
        }
    }
}

// It keeps no state, and passes its content's off as its own.
impl<M, T, R: renderer::Renderer> Widget<M, T, R> for Follow<'_, M, T, R> {
    fn tag(&self) -> tree::Tag {
        self.content.as_widget().tag()
    }

    fn state(&self) -> tree::State {
        self.content.as_widget().state()
    }

    fn children(&self) -> Vec<Tree> {
        self.content.as_widget().children()
    }

    fn diff(&self, tree: &mut Tree) {
        self.content.as_widget().diff(tree);
    }

    fn size(&self) -> Size<Length> {
        self.content.as_widget().size()
    }

    fn size_hint(&self) -> Size<Length> {
        self.content.as_widget().size_hint()
    }

    fn layout(&mut self, tree: &mut Tree, renderer: &R, limits: &layout::Limits) -> layout::Node {
        let limits = limits.shrink(Size::new(0.0, self.below));
        self.content.as_widget_mut().layout(tree, renderer, &limits)
    }

    fn update(
        &mut self,
        tree: &mut Tree,
        event: &Event,
        layout: Layout<'_>,
        cursor: mouse::Cursor,
        renderer: &R,
        clipboard: &mut dyn Clipboard,
        shell: &mut Shell<'_, M>,
        viewport: &Rectangle,
    ) {
        let content = self.content.as_widget_mut();
        content.update(
            tree, event, layout, cursor, renderer, clipboard, shell, viewport,
        );
        if matches!(event, Event::Window(window::Event::RedrawRequested(_))) {
            let mut find = Find::default();
            content.operate(tree, layout, renderer, &mut find);
            if let Some(distance) = find.distance() {
                content.operate(tree, layout, renderer, &mut ScrollBy(Some(distance)));
                // Once more, to put an input method's window in place too.
                shell.request_redraw();
            }
        }
    }

    fn draw(
        &self,
        tree: &Tree,
        renderer: &mut R,
        theme: &T,
        style: &renderer::Style,
        layout: Layout<'_>,
        cursor: mouse::Cursor,
        viewport: &Rectangle,
    ) {
        self.content
            .as_widget()
            .draw(tree, renderer, theme, style, layout, cursor, viewport);
    }

    fn operate(
        &mut self,
        tree: &mut Tree,
        layout: Layout<'_>,
        renderer: &R,
        operation: &mut dyn Operation,
    ) {
        self.content
            .as_widget_mut()
            .operate(tree, layout, renderer, operation);
    }

    fn mouse_interaction(
        &self,
        tree: &Tree,
        layout: Layout<'_>,
        cursor: mouse::Cursor,
        viewport: &Rectangle,
        renderer: &R,
    ) -> mouse::Interaction {
        self.content
            .as_widget()
            .mouse_interaction(tree, layout, cursor, viewport, renderer)
    }

    fn overlay<'b>(
        &'b mut self,
        tree: &'b mut Tree,
        layout: Layout<'b>,
        renderer: &R,
        viewport: &Rectangle,
        translation: Vector,
    ) -> Option<overlay::Element<'b, M, T, R>> {
        self.content
            .as_widget_mut()
            .overlay(tree, layout, renderer, viewport, translation)
    }
}

impl<'a, M: 'a, T: 'a, R: renderer::Renderer + 'a> From<Follow<'a, M, T, R>>
    for Element<'a, M, T, R>
{
    fn from(follow: Follow<'a, M, T, R>) -> Self {
        Element::new(follow)
    }
}
