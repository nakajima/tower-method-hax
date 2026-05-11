# tower-method-hax

Tower middleware for HTML form method overrides.

Browsers only support `GET` and `POST` from HTML forms. This crate lets a `POST`
form include a `_method` field so your app can route it as `DELETE`, `PUT`, or
`PATCH`.

```html
<form method="post" action="/posts/123">
  <input type="hidden" name="_method" value="DELETE">
  <button>Delete</button>
</form>
```

## axum

Enable the `axum` feature:

```toml
tower-method-hax = { version = "0.1", features = ["axum"] }
```

Then wrap your router before serving it:

```rust
use axum::{Router, routing::delete};
use tower_method_hax::axum::MethodOverrideExt;

async fn delete_post() -> &'static str {
    "deleted"
}

let app = Router::new()
    .route("/posts/{id}", delete(delete_post))
    .with_method_override();

axum::serve(listener, app).await.unwrap();
```

## Generic Tower usage

```rust
use tower_layer::Layer;
use tower_method_hax::MethodOverrideLayer;

let service = MethodOverrideLayer::new().layer(service);
```

## Behavior

- Only rewrites `POST` requests.
- Only reads `application/x-www-form-urlencoded` bodies.
- Only allows `DELETE`, `PUT`, and `PATCH`.
- Leaves the original request body unchanged for downstream handlers.
- Ignores missing, invalid, or unsupported `_method` values.
