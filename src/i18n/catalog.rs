use fluent_bundle::{FluentArgs, FluentResource, concurrent::FluentBundle};
use unic_langid::{CharacterDirection, LanguageIdentifier};

pub(super) struct Catalog {
    bundle: FluentBundle<FluentResource>,
}

impl Catalog {
    pub(super) fn new(code: &str, resources: impl IntoIterator<Item = String>) -> Self {
        let locale: LanguageIdentifier = code.parse().expect("validated locale identifier");
        let isolate = locale.character_direction() == CharacterDirection::RTL;
        let mut bundle = FluentBundle::new_concurrent(vec![locale]);
        bundle.add_builtins().expect("unique Fluent builtin names");
        // Keep technical values free of invisible marks in LTR interfaces while
        // isolating embedded values when a right-to-left catalog is selected.
        bundle.set_use_isolating(isolate);
        for source in resources {
            let resource =
                FluentResource::try_new(source).expect("validated embedded Fluent resource");
            bundle
                .add_resource(resource)
                .expect("unique embedded Fluent identifiers");
        }
        Self { bundle }
    }

    pub(super) fn format(&self, id: &str, arguments: Option<&FluentArgs<'_>>) -> Option<String> {
        let message = self.bundle.get_message(id)?;
        let pattern = message.value()?;
        let mut errors = Vec::new();
        let text = self.bundle.format_pattern(pattern, arguments, &mut errors);
        errors.is_empty().then(|| text.into_owned())
    }
}
