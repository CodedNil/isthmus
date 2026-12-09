//! `#[derive(ShaderData)]`: word codecs for structs, unit enums and bitflags.
use proc_macro2::TokenStream;
use quote::quote;
use syn::{Data, DeriveInput, Member};

/// Implements `ShaderData` for the deriving type, with `isthmus` naming the runtime crate path.
pub fn derive(input: &DeriveInput, isthmus: &TokenStream) -> TokenStream {
    let name = &input.ident;
    // Bitflags and unit enums occupy one word, differing only in how they convert it.
    let word = |zero, decode, encode| {
        quote! {
            impl #isthmus::ShaderData for #name {
                const WORDS: usize = 1;
                const ZERO: Self = #zero;
                unsafe fn read_unchecked(words: &[u32], offset: usize) -> Self {
                    let value = unsafe { <u32 as #isthmus::ShaderData>::read_unchecked(words, offset) };
                    #decode
                }
                fn write(self, words: &mut [u32], offset: usize) {
                    <u32 as #isthmus::ShaderData>::write(#encode, words, offset);
                }
            }
        }
    };
    if input.attrs.iter().any(|attribute| {
        attribute.path().is_ident("shader_data")
            && attribute.parse_args::<syn::Ident>().is_ok_and(|option| option == "bitflags")
    }) {
        return word(quote!(Self::empty()), quote!(Self::from_bits_retain(value)), quote!(self.bits()));
    }
    if let Data::Enum(data) = &input.data {
        if data.variants.is_empty() || data.variants.iter().any(|variant| !matches!(variant.fields, syn::Fields::Unit))
        {
            return syn::Error::new_spanned(input, "ShaderData enums must be nonempty unit enums").to_compile_error();
        }
        let variants: Vec<_> = data.variants.iter().map(|variant| &variant.ident).collect();
        let first = variants[0];
        if data.variants.iter().all(|variant| variant.discriminant.is_none()) {
            let count = variants.len() as u32;
            let repr_u32 = input.attrs.iter().any(|attribute| {
                attribute.path().is_ident("repr")
                    && attribute.parse_args::<syn::Ident>().is_ok_and(|repr| repr == "u32")
            });
            let decode = if repr_u32 {
                quote! {
                    if value < #count {
                        // SAFETY: The repr(u32) enum has exactly the discriminants 0..count.
                        unsafe { core::mem::transmute::<u32, Self>(value) }
                    } else { Self::ZERO }
                }
            } else {
                let words = 0..count;
                quote! { match value { #(#words => Self::#variants,)* _ => Self::ZERO } }
            };
            return word(quote!(Self::#first), decode, quote!(self as u32));
        }
        let decode =
            quote! { match value { #(value if value == Self::#variants as u32 => Self::#variants,)* _ => Self::ZERO } };
        let codec = word(quote!(Self::#first), decode, quote!(self as u32));
        return quote! {
            const _: () = {
                #(assert!(#name::#variants as u128 <= u32::MAX as u128, "ShaderData discriminants must fit in u32");)*
            };
            #codec
        };
    }
    let Data::Struct(data) = &input.data else {
        return syn::Error::new_spanned(input, "ShaderData requires a struct or unit enum").to_compile_error();
    };
    for attribute in data.fields.iter().flat_map(|field| &field.attrs) {
        let message = match attribute.path().get_ident().map(ToString::to_string).as_deref() {
            Some("shader_data") => "shader_data storage options belong on the struct",
            Some("cfg" | "cfg_attr") => "ShaderData fields must be identical on every target",
            _ => continue,
        };
        return syn::Error::new_spanned(attribute, message).to_compile_error();
    }
    let mut generics = input.generics.clone();
    for parameter in generics.type_params_mut() {
        parameter.bounds.push(syn::parse_quote!(#isthmus::ShaderData));
    }
    let (impl_generics, type_generics, where_clause) = generics.split_for_impl();
    let mut offset = quote!(0);
    let mut reads = Vec::new();
    let mut zeros = Vec::new();
    let mut writes = Vec::new();
    let mut normalized = false;
    for attribute in input.attrs.iter().filter(|attribute| attribute.path().is_ident("shader_data")) {
        if let Err(error) = attribute.parse_nested_meta(|meta| {
            if !meta.path.is_ident("unorm16") || normalized {
                return Err(meta.error("expected a unique unorm16 option"));
            }
            normalized = true;
            Ok(())
        }) {
            return error.to_compile_error();
        }
    }
    let fields: Vec<_> = data
        .fields
        .iter()
        .enumerate()
        .map(|(index, field)| (field.ident.clone().map_or_else(|| Member::Unnamed(index.into()), Member::Named), field))
        .collect();
    for group in fields.chunks(if normalized { 2 } else { 1 }) {
        let (first, field) = &group[0];
        let ty = &field.ty;
        let codec = if normalized { quote!(#isthmus::Unorm16x2) } else { quote!(#ty) };
        let value = if normalized {
            let second = group.get(1).map_or_else(|| quote!(0.0), |(name, _)| quote!(self.#name));
            quote!(#codec::from_vec2(#isthmus::glam::Vec2::new(self.#first, #second)))
        } else {
            quote!(self.#first)
        };
        writes.push(quote!(<#codec as #isthmus::ShaderData>::write(#value, words, offset + #offset);));
        for ((name, field), component) in group.iter().zip([quote!(x), quote!(y)]) {
            let ty = &field.ty;
            if normalized && !matches!(ty, syn::Type::Path(path) if path.path.is_ident("f32")) {
                return syn::Error::new_spanned(field, "unorm16 requires normalized f32 fields").to_compile_error();
            }
            let decode = normalized.then(|| quote!(.to_vec2().#component));
            zeros.push(quote!(#name: <#ty as #isthmus::ShaderData>::ZERO));
            reads.push(quote!(#name: <#codec as #isthmus::ShaderData>::read_unchecked(words, offset + #offset)#decode));
        }
        offset = quote!(#offset + <#codec as #isthmus::ShaderData>::WORDS);
    }
    quote! {
        impl #impl_generics #isthmus::ShaderData for #name #type_generics #where_clause {
            const WORDS: usize = #offset;
            const ZERO: Self = Self { #(#zeros),* };
            unsafe fn read_unchecked(words: &[u32], offset: usize) -> Self {
                // SAFETY: Field offsets partition the complete record guaranteed by the caller.
                unsafe { Self { #(#reads),* } }
            }
            fn write(self, words: &mut [u32], offset: usize) { #(#writes)* }
        }
    }
}
