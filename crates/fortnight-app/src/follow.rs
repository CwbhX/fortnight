//! Keeps the notes editor's text cursor (caret) visible inside a scrollable page.
//!
//! The notes editor grows with its text, so the outer page scrolls instead of
//! the editor itself. Because iced widgets cannot scroll their parent
//! scrollable directly, the editor flags [`CaretMoved`] via `Widget::operate`,
//! and [`follow_caret`] wraps the scrollable to scroll just far enough to keep
//! the caret in view. This runs before each frame is drawn and only when the
//! caret moves, so the user can still scroll away manually.

use iced::advanced::widget::operation::{Operation, Scrollable, scrollable::AbsoluteOffset};
use iced::advanced::widget::{Id, Tree, tree};
use iced::advanced::{Clipboard, Layout, Shell, Widget, layout, mouse, overlay, renderer};
use iced::{Element, Event, Length, Rectangle, Size, Vector, window};
use std::any::Any;

/// Minimum space kept above and below the caret.
const MARGIN: f32 = 24.0;

/// Passed to `Operation::custom` along with the caret's bounds. Set to `true`
/// when the caret has moved since the last scroll adjustment.
#[derive(Debug, Default)]
pub struct CaretMoved(pub bool);

/// Wraps a scrollable `content` and scrolls it to keep a moving caret in view.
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
    /// Reserves `height` pixels at the bottom for sibling widgets below this
    /// one in a column, so tall content does not push them out.
    pub fn leave_below(mut self, height: f32) -> Self {
        self.below = height;
        self
    }
}

/// Finds the scrollable's visible area and the caret's bounds (if the caret moved).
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
    /// Vertical scroll offset needed to bring the caret into view (negative scrolls up).
    fn distance(&self) -> Option<f32> {
        let (view, caret) = (self.view?, self.caret?);
        let above = caret.y - MARGIN - view.y;
        let below = caret.y + caret.height + MARGIN - (view.y + view.height);
        if above < 0.0 {
            Some(above)
        } else if below > 0.0 {
            // If the view is too short for both margins, keep the top of the caret visible.
            Some(below.min(above))
        } else {
            None
        }
    }
}

/// Scrolls the first scrollable widget vertically by the given offset.
struct ScrollBy(Option<f32>);

impl Operation for ScrollBy {
    // Stop at the outer scrollable; no need to visit its children.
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

// Stateless wrapper: delegates all widget state and tree structure to `self.content`.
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
                // Request one more redraw so the input method window moves to the new caret position.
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
