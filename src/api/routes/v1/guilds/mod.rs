use actix_web::{HttpRequest, HttpResponse, Scope, web};
use uuid::Uuid;

use crate::{
    characters,
    compositions::{
        dto::{CompositionsQuery, CreateCompositionRequestDto, UpdateCompositionRequestDto},
        service as compositions,
    },
    guilds::{dto::UpdateGuildRequestDto, service},
    state::AppState,
};

pub fn scope() -> Scope {
    web::scope("/guilds")
        .route(
            "/discovery",
            web::get().to(crate::battlenet::guild_imports::discovery),
        )
        .route(
            "/discovery/sync",
            web::post().to(crate::battlenet::linking::retry),
        )
        .route(
            "/import",
            web::post().to(crate::battlenet::guild_imports::create),
        )
        .route(
            "/{guild_id}/sync",
            web::get().to(crate::battlenet::guild_imports::sync_status),
        )
        .route(
            "/{guild_id}/sync",
            web::post().to(crate::battlenet::guild_imports::sync_retry),
        )
        .route("/by-code/{code}", web::get().to(by_code))
        .route(
            "/{guild_id}/discord",
            web::get().to(crate::discord::links::status),
        )
        .route(
            "/{guild_id}/discord",
            web::delete().to(crate::discord::links::unlink),
        )
        .route(
            "/{guild_id}/discord/install-url",
            web::post().to(crate::discord::links::install_url),
        )
        .route(
            "/{guild_id}/discord/resync",
            web::post().to(crate::discord::links::resync),
        )
        .route("", web::get().to(list))
        .route("/{guild_id}", web::get().to(get))
        .route("/{guild_id}/select", web::put().to(select))
        .route("/{guild_id}", web::patch().to(update))
        .route("/{guild_id}", web::delete().to(delete))
        .route("/{guild_id}/characters", web::get().to(characters_list))
        .route("/{guild_id}/rank-mappings", web::get().to(ranks_list))
        .route("/{guild_id}/rank-mappings", web::put().to(ranks_save))
        .route("/{guild_id}/compositions", web::get().to(compositions_list))
        .route(
            "/{guild_id}/compositions",
            web::post().to(compositions_create),
        )
        .route(
            "/{guild_id}/compositions/by-number/{number}",
            web::get().to(compositions_by_number),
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

async fn list(state: web::Data<AppState>, req: HttpRequest) -> actix_web::Result<HttpResponse> {
    Ok(service::list_guilds_response(state, req).await?)
}

async fn by_code(
    state: web::Data<AppState>,
    req: HttpRequest,
    code: web::Path<String>,
) -> actix_web::Result<HttpResponse> {
    Ok(service::get_guild_by_code_response(state, req, code.into_inner()).await?)
}

async fn select(
    state: web::Data<AppState>,
    req: HttpRequest,
    guild_id: web::Path<Uuid>,
) -> actix_web::Result<HttpResponse> {
    Ok(service::select_guild_response(state, req, guild_id.into_inner()).await?)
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

async fn ranks_list(
    state: web::Data<AppState>,
    req: HttpRequest,
    guild_id: web::Path<Uuid>,
) -> actix_web::Result<HttpResponse> {
    Ok(characters::ranks::list_response(state, req, guild_id.into_inner()).await?)
}

async fn ranks_save(
    state: web::Data<AppState>,
    req: HttpRequest,
    guild_id: web::Path<Uuid>,
    payload: web::Json<characters::ranks::SaveRankMappingsRequestDto>,
) -> actix_web::Result<HttpResponse> {
    Ok(
        characters::ranks::save_response(state, req, guild_id.into_inner(), payload.into_inner())
            .await?,
    )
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

async fn compositions_by_number(
    state: web::Data<AppState>,
    req: HttpRequest,
    path: web::Path<(Uuid, i32)>,
) -> actix_web::Result<HttpResponse> {
    let (guild_id, number) = path.into_inner();
    Ok(compositions::get_composition_by_number_response(state, req, guild_id, number).await?)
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

mod members;
