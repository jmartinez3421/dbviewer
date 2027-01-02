-- Tablas de los ejemplos de sqlserver.sql.
create table clientes (id int identity primary key, nombre nvarchar(50), datos nvarchar(max));
create table pedidos (id int primary key, cliente_id int references clientes (id) on delete cascade, total decimal(10, 2), creado datetime2 default sysdatetime(), constraint positivo check (total >= 0));
create table [Facturas] ([Id] int not null, [Número] varchar(20), [Importe] money, constraint pk_facturas primary key clustered ([Id] asc));
create table [palabras raras] ([order] int, [mi columna] int);
create table palabras ([value] int, [key] int, type int, name sysname, status int, date date);
create table numeros (id int not null primary key nonclustered, n float(53), g geography, u uniqueidentifier rowguidcol default newid(), doble as (id * 2) persisted);
create unique nonclustered index ix_total on pedidos (total desc) include (creado) where total is not null with (fillfactor = 90);
go
create schema ventas;
go
create table ventas.lineas (id int, pedido_id int);
create table historia (id int primary key, n int, desde datetime2 generated always as row start, hasta datetime2 generated always as row end, period for system_time (desde, hasta)) with (system_versioning = on (history_table = dbo.historia_antes));
create sequence contador as bigint start with 1 increment by 1;
go
create function dbo.primeros (@cliente int, @cuantos int) returns table as return select top (@cuantos) id, total from pedidos where cliente_id = @cliente order by total desc;
go
create or alter procedure dbo.cerrar @id int, @filas int = null output with recompile as
begin
  set nocount on;
  if @id is null throw 50001, 'Falta', 1;
  begin try
    begin transaction;
    update pedidos set total = 0 where id = @id;
    set @filas = @@rowcount;
    commit;
  end try
  begin catch
    if @@trancount > 0 rollback;
    throw;
  end catch
end
go
create trigger avisa on pedidos after insert, update as
  if update(total) print 'cambia';
  insert into ventas.lineas (id, pedido_id) select i.id, i.id from inserted i left join deleted d on d.id = i.id where 1 = 0;
go
create view resumen with schemabinding as select cliente_id, count_big(*) as cuantos from dbo.pedidos group by cliente_id;
go
