use actix_web::{Scope, web};

pub fn scope() -> Scope {
    web::scope("/v1")
        .service(auth::scope())
        .service(characters::scope())
        .service(guilds::scope())
        .service(health::scope())
        .service(web::scope("/discord").route(
            "/install/callback",
            web::post().to(crate::discord::links::install_callback),
        ))
}

pub mod auth;
pub mod characters;
pub mod guilds;
pub mod health;
