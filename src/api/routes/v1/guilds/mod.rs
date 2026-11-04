use actix_web::{HttpRequest, HttpResponse, Scope, web};
use uuid::Uuid;

use crate::{
    characters::{
        self,
        manage::{CharacterLookupQuery, CreateCharacterRequestDto},
    },
    compositions::{
        dto::{CompositionsQuery, CreateCompositionRequestDto, UpdateCompositionRequestDto},
        service as compositions,
    },
    guilds::{
        dto::{CreateGuildRequestDto, UpdateGuildRequestDto},
        service,
    },
    state::AppState,
};

pub fn scope() -> Scope {
    web::scope("/guilds")
        .route("", web::post().to(create))
        .route("", web::get().to(list))
        .route("/{guild_id}", web::get().to(get))
        .route("/{guild_id}", web::patch().to(update))
        .route("/{guild_id}", web::delete().to(delete))
        .route("/{guild_id}/characters", web::get().to(characters_list))
        .route("/{guild_id}/characters", web::post().to(characters_create))
        .route(
            "/{guild_id}/characters/lookup",
            web::get().to(characters_lookup),
        )
        .route("/{guild_id}/compositions", web::get().to(compositions_list))
        .route(
            "/{guild_id}/compositions",
            web::post().to(compositions_create),
        )
        .route(
            "/{guild_id}/compositions/{composition_id}",
            web::get().to(compositions_get),
        )
        .route(
            "/{guild_id}/compositions/{composition_id}",
            web::put().to(compositions_update),
        )
        .route(
            "/{guild_id}/compositions/{composition_id}",
            web::delete().to(compositions_delete),
        )
        .route("/{guild_id}/invites", web::post().to(invites::create))
        .route("/{guild_id}/members", web::get().to(members::list))
        .route(
            "/{guild_id}/members/{user_id}",
            web::patch().to(members::update_role),
        )
        .route(
            "/{guild_id}/members/{user_id}",
            web::delete().to(members::reject),
        )
}

pub fn invite_scope() -> Scope {
    web::scope("/guild-invites").route("/{invite_code}/accept", web::post().to(invites::accept))
}

async fn create(
    state: web::Data<AppState>,
    req: HttpRequest,
    payload: web::Json<CreateGuildRequestDto>,
) -> actix_web::Result<HttpResponse> {
    Ok(service::create_guild_response(state, req, payload.into_inner()).await?)
}

async fn list(state: web::Data<AppState>, req: HttpRequest) -> actix_web::Result<HttpResponse> {
    Ok(service::list_guilds_response(state, req).await?)
}

async fn get(
    state: web::Data<AppState>,
    req: HttpRequest,
    guild_id: web::Path<Uuid>,
) -> actix_web::Result<HttpResponse> {
    Ok(service::get_guild_response(state, req, guild_id.into_inner()).await?)
}

async fn update(
    state: web::Data<AppState>,
    req: HttpRequest,
    guild_id: web::Path<Uuid>,
    payload: web::Json<UpdateGuildRequestDto>,
) -> actix_web::Result<HttpResponse> {
    Ok(
        service::update_guild_response(state, req, guild_id.into_inner(), payload.into_inner())
            .await?,
    )
}

async fn delete(
    state: web::Data<AppState>,
    req: HttpRequest,
    guild_id: web::Path<Uuid>,
) -> actix_web::Result<HttpResponse> {
    Ok(service::delete_guild_response(state, req, guild_id.into_inner()).await?)
}

async fn characters_list(
    state: web::Data<AppState>,
    req: HttpRequest,
    guild_id: web::Path<Uuid>,
) -> actix_web::Result<HttpResponse> {
    Ok(
        characters::service::list_guild_characters_response(state, req, guild_id.into_inner())
            .await?,
    )
}

async fn characters_create(
    state: web::Data<AppState>,
    req: HttpRequest,
    guild_id: web::Path<Uuid>,
    payload: web::Json<CreateCharacterRequestDto>,
) -> actix_web::Result<HttpResponse> {
    Ok(characters::manage::create_character_response(
        state,
        req,
        guild_id.into_inner(),
        payload.into_inner(),
    )
    .await?)
}

async fn characters_lookup(
    state: web::Data<AppState>,
    req: HttpRequest,
    guild_id: web::Path<Uuid>,
    query: web::Query<CharacterLookupQuery>,
) -> actix_web::Result<HttpResponse> {
    Ok(characters::manage::lookup_character_response(
        state,
        req,
        guild_id.into_inner(),
        query.into_inner(),
    )
    .await?)
}

async fn compositions_list(
    state: web::Data<AppState>,
    req: HttpRequest,
    guild_id: web::Path<Uuid>,
    query: web::Query<CompositionsQuery>,
) -> actix_web::Result<HttpResponse> {
    Ok(compositions::list_compositions_response(
        state,
        req,
        guild_id.into_inner(),
        query.into_inner(),
    )
    .await?)
}

async fn compositions_create(
    state: web::Data<AppState>,
    req: HttpRequest,
    guild_id: web::Path<Uuid>,
    payload: web::Json<CreateCompositionRequestDto>,
) -> actix_web::Result<HttpResponse> {
    Ok(compositions::create_composition_response(
        state,
        req,
        guild_id.into_inner(),
        payload.into_inner(),
    )
    .await?)
}

async fn compositions_get(
    state: web::Data<AppState>,
    req: HttpRequest,
    path: web::Path<(Uuid, Uuid)>,
) -> actix_web::Result<HttpResponse> {
    let (guild_id, composition_id) = path.into_inner();
    Ok(compositions::get_composition_response(state, req, guild_id, composition_id).await?)
}

async fn compositions_update(
    state: web::Data<AppState>,
    req: HttpRequest,
    path: web::Path<(Uuid, Uuid)>,
    payload: web::Json<UpdateCompositionRequestDto>,
) -> actix_web::Result<HttpResponse> {
    let (guild_id, composition_id) = path.into_inner();
    Ok(compositions::update_composition_response(
        state,
        req,
        guild_id,
        composition_id,
        payload.into_inner(),
    )
    .await?)
}

async fn compositions_delete(
    state: web::Data<AppState>,
    req: HttpRequest,
    path: web::Path<(Uuid, Uuid)>,
) -> actix_web::Result<HttpResponse> {
    let (guild_id, composition_id) = path.into_inner();
    Ok(compositions::delete_composition_response(state, req, guild_id, composition_id).await?)
}

mod invites;
mod members;
