//! The legal page (publisher, contact, hosting, licence, privacy), and the page the
//! installed app shows without network.

use paquets::prelude::*;

use super::pages::{Ctx, button_link, layout, page_hero};
use crate::i18n::L;
use crate::icons::{icon, mark};
use crate::islands::{REPO, page_label};
use crate::routes::Page as PageKind;

/// A paragraph of the legal page: its anchor, its title, its text.
struct Part {
    id: &'static str,
    title: L,
    text: L,
}

const PARTS: [Part; 6] = [
    Part {
        id: "publisher",
        title: L("Publisher", "Éditeur", "Editor"),
        text: L(
            "This site is published by Maxime Nathan Lestage, the author of RUNIX. To write to him, open an issue of the project on GitHub.",
            "Ce site est publié par Maxime Nathan Lestage, auteur de RUNIX. Pour lui écrire, ouvrez un ticket du projet sur GitHub.",
            "Este sitio lo publica Maxime Nathan Lestage, autor de RUNIX. Para escribirle, abre una incidencia del proyecto en GitHub.",
        ),
    },
    Part {
        id: "hosting",
        title: L("Hosting", "Hébergement", "Alojamiento"),
        text: L(
            "The pages are served by GitHub Pages: GitHub, Inc., 88 Colin P. Kelly Jr. Street, San Francisco, CA 94107, United States. Like any host, GitHub may keep technical data, such as your IP address, in its logs.",
            "Les pages sont servies par GitHub Pages : GitHub, Inc., 88 Colin P. Kelly Jr. Street, San Francisco, CA 94107, États-Unis. Comme tout hébergeur, GitHub peut garder des données techniques, comme votre adresse IP, dans ses journaux.",
            "Las páginas las sirve GitHub Pages: GitHub, Inc., 88 Colin P. Kelly Jr. Street, San Francisco, CA 94107, Estados Unidos. Como cualquier alojamiento, GitHub puede guardar datos técnicos, como tu dirección IP, en sus registros.",
        ),
    },
    Part {
        id: "privacy",
        title: L("Privacy", "Confidentialité", "Privacidad"),
        text: L(
            "This site collects nothing: no account, no form, no cookie, no tracker, no audience measurement. Its fonts, scripts and images all come from the site itself.",
            "Ce site ne collecte rien : ni compte, ni formulaire, ni cookie, ni traceur, ni mesure d'audience. Ses polices, ses scripts et ses images viennent tous du site lui-même.",
            "Este sitio no recoge nada: ni cuentas, ni formularios, ni cookies, ni rastreadores, ni medición de audiencia. Sus fuentes, scripts e imágenes vienen todos del propio sitio.",
        ),
    },
    Part {
        id: "device",
        title: L("On your device", "Sur votre appareil", "En tu dispositivo"),
        text: L(
            "Your browser remembers the language of the last page you read, and a copy of the pages you visit, so that the site works offline. Nothing of this is sent anywhere. To delete it, clear the data of this site in your browser.",
            "Votre navigateur retient la langue de la dernière page lue et une copie des pages visitées, pour que le site fonctionne hors ligne. Rien de tout cela n'est envoyé. Pour l'effacer, supprimez les données de ce site dans votre navigateur.",
            "Tu navegador recuerda el idioma de la última página leída y una copia de las páginas visitadas, para que el sitio funcione sin conexión. Nada de esto se envía. Para borrarlo, elimina los datos de este sitio en tu navegador.",
        ),
    },
    Part {
        id: "licence",
        title: L("Licence", "Licence", "Licencia"),
        text: L(
            "All rights reserved. The code of RUNIX and of this site can be read on GitHub, but it may not be copied or reused without the written permission of its author.",
            "Tous droits réservés. Le code de RUNIX et de ce site peut être lu sur GitHub, mais il ne peut être ni copié ni réutilisé sans l'autorisation écrite de son auteur.",
            "Todos los derechos reservados. El código de RUNIX y de este sitio puede leerse en GitHub, pero no puede copiarse ni reutilizarse sin la autorización escrita de su autor.",
        ),
    },
    Part {
        id: "trademarks",
        title: L("Trademarks", "Marques", "Marcas"),
        text: L(
            "RUNIX is an independent project. The products it works with are named only to say what it does; their names and trademarks belong to their owners.",
            "RUNIX est un projet indépendant. Les produits avec lesquels il fonctionne ne sont nommés que pour dire ce qu'il fait ; leurs noms et leurs marques appartiennent à leurs propriétaires.",
            "RUNIX es un proyecto independiente. Los productos con los que funciona se nombran solo para decir lo que hace; sus nombres y marcas pertenecen a sus propietarios.",
        ),
    },
];

pub fn legal(ctx: &Ctx<'_>) -> Page {
    let title = ctx.t(page_label(PageKind::Legal));
    let lead = ctx.t(L(
        "Who publishes this site, who hosts it, and what stays on your device.",
        "Qui publie ce site, qui l'héberge, et ce qui reste sur votre appareil.",
        "Quién publica este sitio, quién lo aloja y qué se queda en tu dispositivo.",
    ));
    let content = main()
        .class("page")
        .child(page_hero(ctx, PageKind::Legal, title, lead))
        .child(
            section().class("section legal").child(
                div()
                    .class("wrap")
                    .children(PARTS.iter().enumerate().map(|(i, part)| {
                        article()
                            .class("legal__part")
                            .id(part.id)
                            .child(p().class("card__num").text(format!("{:02}", i + 1)))
                            .child(h2().text(ctx.t(part.title)))
                            .child(p().text(ctx.t(part.text)))
                    }))
                    .child(
                        div()
                            .class("cta__actions")
                            .child(button_link(
                                format!("{REPO}/issues"),
                                "btn--primary",
                                vec![
                                    icon("github").into(),
                                    span()
                                        .text(ctx.t(L(
                                            "Write to the author",
                                            "Écrire à l'auteur",
                                            "Escribir al autor",
                                        )))
                                        .into(),
                                ],
                            ))
                            .child(home_button(ctx)),
                    ),
            ),
        );
    layout(ctx, &format!("{title} — RUNIX"), lead, content)
}

fn home_button(ctx: &Ctx<'_>) -> Element {
    button_link(
        ctx.page(PageKind::Home).href(),
        "btn--ghost",
        vec![
            span()
                .text(ctx.t(L(
                    "Back to the overview",
                    "Retour à la présentation",
                    "Volver a la presentación",
                )))
                .into(),
            icon("arrow").into(),
        ],
    )
}

/// What the service worker shows without network, for a page that is not on the device.
pub fn offline(ctx: &Ctx<'_>) -> Page {
    let title = ctx.t(L(
        "You are offline",
        "Vous êtes hors ligne",
        "Estás sin conexión",
    ));
    let text = ctx.t(L(
        "This page is not saved on your device yet. Check your connection, then try again. The pages you have already opened can still be read.",
        "Cette page n'est pas encore gardée sur votre appareil. Vérifiez votre connexion, puis réessayez. Les pages que vous avez déjà ouvertes restent lisibles.",
        "Esta página aún no está guardada en tu dispositivo. Comprueba tu conexión y vuelve a intentarlo. Las páginas que ya has abierto se pueden seguir leyendo.",
    ));
    let content = main()
        .class("nf")
        .child(div().class("phero__grid").attr("aria-hidden", "true"))
        .child(
            div()
                .class("wrap")
                .child(div().class("nf__mark").child(mark()))
                .child(
                    p().class("sim__logs nf__log").child(
                        span()
                            .attr("data-kind", "err")
                            .text("network unreachable · job queued"),
                    ),
                )
                .child(h1().class("phero__title").text(title))
                .child(p().class("lead").text(text))
                .child(
                    div()
                        .class("cta__actions")
                        // A form without an address sends to the page asked for: the
                        // same one, again.
                        .child(
                            form().class("nf__retry").child(
                                button()
                                    .class("btn btn--primary btn--lg")
                                    .attr("type", "submit")
                                    .child(icon("retry"))
                                    .child(span().text(ctx.t(L(
                                        "Try again",
                                        "Réessayer",
                                        "Reintentar",
                                    )))),
                            ),
                        )
                        .child(home_button(ctx).class("btn--lg")),
                ),
        );
    layout(ctx, &format!("{title} — RUNIX"), text, content)
}
